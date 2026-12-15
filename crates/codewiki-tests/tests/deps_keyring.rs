//! Probe tests of the facade `codewiki::deps::pykeyring` (the Python library keyring 25.7.0).
//!
//! Each test is one probe recorded on the Python package `keyring`. It runs what the probe ran through the
//! facade's public API, prints it the way the probe printed it (`json.dumps(.., sort_keys=True,
//! indent=1)`) and compares it with the recorded output of the real library.
//!
//! These tests never reach the real system keyring:
//! - before anything else, every test points the PROCESS's session bus address at a socket that
//!   does not exist (`no_real_keyring`), as the probes did. The facade opens the system's store once
//!   per process, through the process's environment, so the store can never open here;
//! - each test has its own `py::env::isolate()` overlay with a temporary config folder;
//! - the Secret Service probe uses `KEYRING.set(FakeSecretService::backend())`, the facade's Secret
//!   Service in memory, which logs each D-Bus request.

use std::sync::Once;

use codewiki::deps::pykeyring::{
    self, FakeSecretService, KeyringError, KeyringErrorClass, KEYRING, NO_KEYRING_MESSAGE,
};
use codewiki::py;
use codewiki::py::exceptions::PyException;
use serde_json::{json, Map, Value};

const SERVICE: &str = "codewiki";
const ACCOUNT: &str = "api_key";
const BOGUS_BUS: &str = "unix:path=/nonexistent/keyring-probe-bus";

static NO_REAL_KEYRING: Once = Once::new();

/// Points the process's session bus at nothing, before any test can open the system's store.
fn no_real_keyring() {
    NO_REAL_KEYRING.call_once(|| {
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", BOGUS_BUS);
        std::env::remove_var("PYTHON_KEYRING_BACKEND");
    });
    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").as_deref(),
        Ok(BOGUS_BUS)
    );
}

/// The probe's folder of its own: a temporary home with the config and data folders of the library.
struct Home {
    dir: tempfile::TempDir,
    _env: py::env::EnvGuard,
}

impl Home {
    fn new() -> Home {
        no_real_keyring();
        let dir = tempfile::Builder::new()
            .prefix("keyring-probe-home")
            .tempdir()
            .expect("tempdir");
        let env = py::env::isolate();
        py::env::set("DBUS_SESSION_BUS_ADDRESS", BOGUS_BUS);
        py::env::remove("PYTHON_KEYRING_BACKEND");
        py::env::remove("XDG_CURRENT_DESKTOP");
        py::env::set("HOME", &dir.path().join("home").to_string_lossy());
        Home { dir, _env: env }
    }

    /// `run(name, ..)` of backend_selection.py: the folders of one case.
    fn case(&self, name: &str, backend_env: Option<&str>, config: Option<&str>) {
        let home = self.dir.path().join(name);
        let cfg_dir = home.join("config").join("python_keyring");
        std::fs::create_dir_all(&cfg_dir).expect("config folder");
        if let Some(text) = config {
            std::fs::write(cfg_dir.join("keyringrc.cfg"), text).expect("keyringrc.cfg");
        }
        py::env::set("XDG_CONFIG_HOME", &home.join("config").to_string_lossy());
        py::env::set("XDG_DATA_HOME", &home.join("data").to_string_lossy());
        match backend_env {
            Some(v) => py::env::set("PYTHON_KEYRING_BACKEND", v),
            None => py::env::remove("PYTHON_KEYRING_BACKEND"),
        }
    }
}

fn dumps_indent(v: &Value) -> String {
    py::json::dumps(v, &py::json::DumpOptions::indent(1).sorted())
}

fn dumps_sorted(v: &Value) -> String {
    py::json::dumps(v, &py::json::DumpOptions::default().sorted())
}

/// Compares the printed text with the recorded one, line by line.
fn finish(got: &str, expected: &str, what: &str) {
    let want: Vec<&str> = expected.lines().collect();
    let got: Vec<&str> = got.lines().collect();
    let mut problems = Vec::new();
    for i in 0..want.len().max(got.len()) {
        let w = want.get(i).copied();
        let g = got.get(i).copied();
        if w != g {
            problems.push(format!(
                "line {}:\n  expected: {}\n  got:      {}",
                i + 1,
                w.unwrap_or("<no line>"),
                g.unwrap_or("<no line>")
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "{what}: {} of {} lines differ from the recorded output of keyring:\n{}",
        problems.len(),
        want.len(),
        problems.join("\n")
    );
}

/// `config_manager.ConfigManager._check_keyring_available`.
fn check_keyring_available() -> bool {
    pykeyring::get_password(SERVICE, "__test__").is_ok()
}

/// The value a call returned, as JSON (`None` is `null`).
fn returned<T: Into<Value>>(v: Option<T>) -> Value {
    match v {
        Some(v) => v.into(),
        None => Value::Null,
    }
}

// ---------------------------------------------------------------- errors.py

/// `[b.__name__ for b in cls.__bases__]` and `issubclass(cls, RuntimeError)` of keyring.errors: the
/// class tree of Python, which a Rust enum does not have (keyring/errors.py).
fn bases(class: &KeyringErrorClass) -> (Vec<&'static str>, bool) {
    match class {
        KeyringErrorClass::KeyringError => (vec!["Exception"], false),
        KeyringErrorClass::NoKeyringError => (vec!["KeyringError", "RuntimeError"], true),
        _ => (vec!["KeyringError"], false),
    }
}

/// `issubclass(cls, Exception)`: every class of the facade's error is a Rust error.
fn is_exception<E: std::error::Error>(_: &E) -> bool {
    true
}

#[test]
fn errors() {
    no_real_keyring();
    let classes = [
        KeyringErrorClass::KeyringError,
        KeyringErrorClass::PasswordSetError,
        KeyringErrorClass::PasswordDeleteError,
        KeyringErrorClass::InitError,
        KeyringErrorClass::KeyringLocked,
        KeyringErrorClass::NoKeyringError,
    ];
    let mut out = Map::new();
    for class in classes {
        let e = KeyringError::new(class.clone(), "some message");
        let (bases, is_runtime_error) = bases(&class);
        out.insert(
            e.class_name().to_string(),
            json!({
                "is_keyring_error": e.is_keyring_error(),
                "is_exception": is_exception(&e),
                "is_runtime_error": is_runtime_error,
                "bases": bases,
                "str": e.to_string(),
            }),
        );
        assert_eq!(e.message, "some message");
        assert_eq!(e.detail, None);
    }
    // A class that is not one of keyring.errors is never a KeyringError.
    let other = KeyringError::new(KeyringErrorClass::Other("ValueError".to_string()), "x");
    assert!(!other.is_keyring_error());
    assert_eq!(other.class_name(), "ValueError");
    finish(&dumps_indent(&Value::Object(out)), ERRORS, "errors.py");
}

// ---------------------------------------------------------------- no_backend.py

/// `call(fn, *args)` of no_backend.py.
fn call_full<T: Into<Value>>(r: Result<Option<T>, KeyringError>) -> Value {
    match r {
        Ok(v) => json!({ "returned": returned(v) }),
        Err(e) => json!({
            "raised": e.class_name(),
            "module": if e.is_keyring_error() { "keyring.errors" } else { "builtins" },
            "is_keyring_error": e.is_keyring_error(),
            "message": e.to_string(),
        }),
    }
}

#[test]
fn no_backend() {
    let home = Home::new();
    let tmp = home.dir.path();
    py::env::set("XDG_CONFIG_HOME", &tmp.join("config").to_string_lossy());
    py::env::set("XDG_DATA_HOME", &tmp.join("data").to_string_lossy());

    let backend = match pykeyring::get_keyring() {
        Ok(b) => b.name().to_string(),
        Err(e) => format!("<get_keyring raised {}: {}>", e.class_name(), e),
    };
    let out = json!({
        "backend": backend,
        "check_keyring_available": check_keyring_available(),
        "get_password": call_full(pykeyring::get_password(SERVICE, ACCOUNT)),
        "set_password": call_full(pykeyring::set_password(SERVICE, ACCOUNT, "sk-test-1234").map(|()| None::<Value>)),
        "delete_password": call_full(pykeyring::delete_password(SERVICE, ACCOUNT).map(|()| None::<Value>)),
    });
    assert_eq!(
        pykeyring::get_password(SERVICE, ACCOUNT)
            .unwrap_err()
            .message,
        NO_KEYRING_MESSAGE
    );
    finish(&dumps_indent(&out), NO_BACKEND, "no_backend.py");
}

// ---------------------------------------------------------------- backend_selection.py

/// `call(fn, *args)` of the child of backend_selection.py.
fn call_short<T: Into<Value>>(r: Result<Option<T>, KeyringError>) -> Value {
    match r {
        Ok(v) => json!({ "returned": returned(v) }),
        Err(e) => json!({ "raised": e.class_name(), "is_keyring_error": e.is_keyring_error() }),
    }
}

/// The child of backend_selection.py, on the case's environment.
fn child() -> Value {
    let mut out = Map::new();
    out.insert(
        "check_keyring_available".into(),
        json!(check_keyring_available()),
    );
    out.insert(
        "get_before".into(),
        call_short(pykeyring::get_password(SERVICE, ACCOUNT)),
    );
    out.insert(
        "set".into(),
        call_short(
            pykeyring::set_password(SERVICE, ACCOUNT, "sk-test-1234").map(|()| None::<Value>),
        ),
    );
    out.insert(
        "get_after_set".into(),
        call_short(pykeyring::get_password(SERVICE, ACCOUNT)),
    );
    out.insert(
        "delete".into(),
        call_short(pykeyring::delete_password(SERVICE, ACCOUNT).map(|()| None::<Value>)),
    );
    Value::Object(out)
}

/// The recorded line of a case, with the facade's known differences (contract, "Known differences
/// from Python"): with no bus, the named Secret Service backend raises `FileNotFoundError` in Python
/// and `RuntimeError` here; both are an error that is not a KeyringError.
fn expected_selection() -> String {
    let mut v: Value = serde_json::from_str(BACKEND_SELECTION).expect("recorded JSON");
    let case = v
        .get_mut("env_secret_service_unreachable")
        .and_then(Value::as_object_mut)
        .expect("env_secret_service_unreachable");
    for step in ["get_before", "set", "get_after_set", "delete"] {
        let r = case
            .get_mut(step)
            .and_then(Value::as_object_mut)
            .expect("step");
        assert_eq!(r.get("raised"), Some(&json!("FileNotFoundError")));
        r.insert("raised".into(), json!("RuntimeError"));
    }
    dumps_indent(&v)
}

#[test]
fn backend_selection() {
    let home = Home::new();
    let cases: [(&str, &str, Option<&str>, Option<&str>); 11] = [
        ("default_no_keyring", "default", None, None),
        (
            "env_null",
            "env_null",
            Some("keyring.backends.null.Keyring"),
            None,
        ),
        (
            "env_fail",
            "env_fail",
            Some("keyring.backends.fail.Keyring"),
            None,
        ),
        (
            "env_unknown_module",
            "env_unknown",
            Some("no_such_module.Keyring"),
            None,
        ),
        (
            "env_unknown_class",
            "env_unknown_class",
            Some("keyring.backends.null.NoSuchClass"),
            None,
        ),
        ("env_empty", "env_empty", Some(""), None),
        (
            "env_secret_service_unreachable",
            "env_ss",
            Some("keyring.backends.SecretService.Keyring"),
            None,
        ),
        (
            "config_null",
            "config_null",
            None,
            Some("[backend]\ndefault-keyring=keyring.backends.null.Keyring\n"),
        ),
        (
            "config_fail",
            "config_fail",
            None,
            Some("[backend]\ndefault-keyring=keyring.backends.fail.Keyring\n"),
        ),
        (
            "config_no_backend_section",
            "config_other",
            None,
            Some("[other]\nkey=value\n"),
        ),
        (
            "config_and_env_env_wins",
            "config_env",
            Some("keyring.backends.null.Keyring"),
            Some("[backend]\ndefault-keyring=keyring.backends.fail.Keyring\n"),
        ),
    ];
    let mut out = Map::new();
    for (key, folder, backend_env, config) in cases {
        home.case(folder, backend_env, config);
        let result = child();
        // The child printed one line with sort_keys=True: the same object, printed that way, must be
        // valid JSON of one line.
        assert!(!dumps_sorted(&result).contains('\n'));
        out.insert(key.to_string(), result);
    }
    finish(
        &dumps_indent(&Value::Object(out)),
        &expected_selection(),
        "backend_selection.py",
    );
}

// ---------------------------------------------------------------- secret_service_backend.py

/// `call(fn, *args)` of secret_service_backend.py (its `result`).
fn call_ss<T: Into<Value>>(r: Result<Option<T>, KeyringError>) -> Value {
    match r {
        Ok(v) => json!({ "returned": returned(v) }),
        Err(e) => json!({
            "raised": e.class_name(),
            "is_keyring_error": e.is_keyring_error(),
            "message": e.to_string(),
        }),
    }
}

/// `bytes.decode("utf-8", "backslashreplace")`: how the probe prints a secret.
fn backslashreplace(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out
}

/// `step(name, fn, *args)` of secret_service_backend.py: the result, the requests the call made and
/// the items of the collection after it.
fn ss_step(fake: &FakeSecretService, name: &str, result: Value) -> Value {
    let requests: Vec<Value> = fake.take_requests().iter().map(|r| r.to_json()).collect();
    let items: Vec<Value> = fake
        .items()
        .iter()
        .map(|item| {
            let attributes: Map<String, Value> = item
                .attributes
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect();
            json!({
                "label": item.label,
                "attributes": attributes,
                "secret": backslashreplace(&item.secret),
            })
        })
        .collect();
    json!({ "step": name, "result": result, "requests": requests, "items": items })
}

#[test]
fn secret_service_backend() {
    let _home = Home::new();
    let fake = FakeSecretService::new();
    let _patch = KEYRING.set(fake.backend());
    assert_eq!(
        pykeyring::get_keyring().expect("patched backend").name(),
        "keyring.backends.SecretService.Keyring"
    );

    let unit = |r: Result<(), KeyringError>| r.map(|()| None::<Value>);
    let get = |username: &str| call_ss(pykeyring::get_password(SERVICE, username));
    let set = |password: &str| call_ss(unit(pykeyring::set_password(SERVICE, ACCOUNT, password)));
    let delete = || call_ss(unit(pykeyring::delete_password(SERVICE, ACCOUNT)));
    let mut steps: Vec<Value> = Vec::new();
    let mut step = |name: &str, result: Value| steps.push(ss_step(&fake, name, result));

    // The log starts empty: nothing was asked before the first step.
    assert!(fake.take_requests().is_empty());
    step("check_available", get("__test__"));
    step("get_missing", get(ACCOUNT));
    step("delete_missing", delete());
    step("set", set("sk-test-1234"));
    step("get", get(ACCOUNT));
    let non_ascii = "sk-\u{fc}n\u{ef}-\u{43a}\u{43b}\u{44e}\u{447}-\u{9375}";
    step("set_again_non_ascii", set(non_ascii));
    step("get_non_ascii", get(ACCOUNT));
    step("set_empty", set(""));
    step("get_empty", get(ACCOUNT));
    step("delete", delete());
    step("get_after_delete", get(ACCOUNT));

    // An item another program wrote (the Rust build: attributes `service` and `username` only, its own
    // label), then a second item of this library next to it: the first one found is read, and only the
    // first is deleted.
    fake.add_item(
        "keyring:api_key@codewiki",
        &[("service", SERVICE), ("username", ACCOUNT)],
        b"sk-from-rust",
        "application/octet-stream",
    );
    step("get_foreign_item", get(ACCOUNT));
    step("set_next_to_foreign_item", set("sk-new"));
    step("get_with_two_items", get(ACCOUNT));
    step("delete_with_two_items", delete());
    step("delete_last_item", delete());

    // A password that is not UTF-8 in the store.
    fake.add_item(
        "bad",
        &[("service", SERVICE), ("username", ACCOUNT)],
        b"\xff\xfe\x00bad",
        "text/plain",
    );
    step("get_not_utf8", get(ACCOUNT));
    fake.clear_items();

    // A locked collection whose unlock prompt the user dismissed.
    fake.set_locked(true);
    step("get_locked", get(ACCOUNT));
    step("set_locked", set("sk-test-1234"));
    step("delete_locked", delete());

    finish(
        &dumps_indent(&Value::Array(steps)),
        SECRET_SERVICE_BACKEND,
        "secret_service_backend.py",
    );
}

// ---------------------------------------------------------------- the recorded output of keyring 25.7.0

const BACKEND_SELECTION: &str = r##"{
 "config_and_env_env_wins": {
  "check_keyring_available": true,
  "delete": {
   "returned": null
  },
  "get_after_set": {
   "returned": null
  },
  "get_before": {
   "returned": null
  },
  "set": {
   "returned": null
  }
 },
 "config_fail": {
  "check_keyring_available": false,
  "delete": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "get_after_set": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "get_before": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "set": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  }
 },
 "config_no_backend_section": {
  "check_keyring_available": false,
  "delete": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "get_after_set": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "get_before": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "set": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  }
 },
 "config_null": {
  "check_keyring_available": true,
  "delete": {
   "returned": null
  },
  "get_after_set": {
   "returned": null
  },
  "get_before": {
   "returned": null
  },
  "set": {
   "returned": null
  }
 },
 "default_no_keyring": {
  "check_keyring_available": false,
  "delete": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "get_after_set": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "get_before": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "set": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  }
 },
 "env_empty": {
  "check_keyring_available": false,
  "delete": {
   "is_keyring_error": false,
   "raised": "ValueError"
  },
  "get_after_set": {
   "is_keyring_error": false,
   "raised": "ValueError"
  },
  "get_before": {
   "is_keyring_error": false,
   "raised": "ValueError"
  },
  "set": {
   "is_keyring_error": false,
   "raised": "ValueError"
  }
 },
 "env_fail": {
  "check_keyring_available": false,
  "delete": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "get_after_set": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "get_before": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  },
  "set": {
   "is_keyring_error": true,
   "raised": "NoKeyringError"
  }
 },
 "env_null": {
  "check_keyring_available": true,
  "delete": {
   "returned": null
  },
  "get_after_set": {
   "returned": null
  },
  "get_before": {
   "returned": null
  },
  "set": {
   "returned": null
  }
 },
 "env_secret_service_unreachable": {
  "check_keyring_available": false,
  "delete": {
   "is_keyring_error": false,
   "raised": "FileNotFoundError"
  },
  "get_after_set": {
   "is_keyring_error": false,
   "raised": "FileNotFoundError"
  },
  "get_before": {
   "is_keyring_error": false,
   "raised": "FileNotFoundError"
  },
  "set": {
   "is_keyring_error": false,
   "raised": "FileNotFoundError"
  }
 },
 "env_unknown_class": {
  "check_keyring_available": false,
  "delete": {
   "is_keyring_error": false,
   "raised": "AttributeError"
  },
  "get_after_set": {
   "is_keyring_error": false,
   "raised": "AttributeError"
  },
  "get_before": {
   "is_keyring_error": false,
   "raised": "AttributeError"
  },
  "set": {
   "is_keyring_error": false,
   "raised": "AttributeError"
  }
 },
 "env_unknown_module": {
  "check_keyring_available": false,
  "delete": {
   "is_keyring_error": false,
   "raised": "ModuleNotFoundError"
  },
  "get_after_set": {
   "is_keyring_error": false,
   "raised": "ModuleNotFoundError"
  },
  "get_before": {
   "is_keyring_error": false,
   "raised": "ModuleNotFoundError"
  },
  "set": {
   "is_keyring_error": false,
   "raised": "ModuleNotFoundError"
  }
 }
}
"##;

const ERRORS: &str = r##"{
 "InitError": {
  "bases": [
   "KeyringError"
  ],
  "is_exception": true,
  "is_keyring_error": true,
  "is_runtime_error": false,
  "str": "some message"
 },
 "KeyringError": {
  "bases": [
   "Exception"
  ],
  "is_exception": true,
  "is_keyring_error": true,
  "is_runtime_error": false,
  "str": "some message"
 },
 "KeyringLocked": {
  "bases": [
   "KeyringError"
  ],
  "is_exception": true,
  "is_keyring_error": true,
  "is_runtime_error": false,
  "str": "some message"
 },
 "NoKeyringError": {
  "bases": [
   "KeyringError",
   "RuntimeError"
  ],
  "is_exception": true,
  "is_keyring_error": true,
  "is_runtime_error": true,
  "str": "some message"
 },
 "PasswordDeleteError": {
  "bases": [
   "KeyringError"
  ],
  "is_exception": true,
  "is_keyring_error": true,
  "is_runtime_error": false,
  "str": "some message"
 },
 "PasswordSetError": {
  "bases": [
   "KeyringError"
  ],
  "is_exception": true,
  "is_keyring_error": true,
  "is_runtime_error": false,
  "str": "some message"
 }
}
"##;

const NO_BACKEND: &str = r##"{
 "backend": "keyring.backends.fail.Keyring",
 "check_keyring_available": false,
 "delete_password": {
  "is_keyring_error": true,
  "message": "No recommended backend was available. Install a recommended 3rd party backend package; or, install the keyrings.alt package if you want to use the non-recommended backends. See https://pypi.org/project/keyring for details.",
  "module": "keyring.errors",
  "raised": "NoKeyringError"
 },
 "get_password": {
  "is_keyring_error": true,
  "message": "No recommended backend was available. Install a recommended 3rd party backend package; or, install the keyrings.alt package if you want to use the non-recommended backends. See https://pypi.org/project/keyring for details.",
  "module": "keyring.errors",
  "raised": "NoKeyringError"
 },
 "set_password": {
  "is_keyring_error": true,
  "message": "No recommended backend was available. Install a recommended 3rd party backend package; or, install the keyrings.alt package if you want to use the non-recommended backends. See https://pypi.org/project/keyring for details.",
  "module": "keyring.errors",
  "raised": "NoKeyringError"
 }
}
"##;

const SECRET_SERVICE_BACKEND: &str = r##"[
 {
  "items": [],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "__test__"
    },
    "call": "Collection.search_items"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "check_available"
 },
 {
  "items": [],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "get_missing"
 },
 {
  "items": [],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   }
  ],
  "result": {
   "is_keyring_error": true,
   "message": "No such password!",
   "raised": "PasswordDeleteError"
  },
  "step": "delete_missing"
 },
 {
  "items": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": "sk-test-1234"
   }
  ],
  "requests": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.create_item",
    "content_type": "text/plain",
    "label": "Password for 'api_key' on 'codewiki'",
    "replace": true,
    "secret_type": "str"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "set"
 },
 {
  "items": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": "sk-test-1234"
   }
  ],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "call": "Item.get_secret",
    "label": "Password for 'api_key' on 'codewiki'"
   }
  ],
  "result": {
   "returned": "sk-test-1234"
  },
  "step": "get"
 },
 {
  "items": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": "sk-\u00fcn\u00ef-\u043a\u043b\u044e\u0447-\u9375"
   }
  ],
  "requests": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.create_item",
    "content_type": "text/plain",
    "label": "Password for 'api_key' on 'codewiki'",
    "replace": true,
    "secret_type": "str"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "set_again_non_ascii"
 },
 {
  "items": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": "sk-\u00fcn\u00ef-\u043a\u043b\u044e\u0447-\u9375"
   }
  ],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "call": "Item.get_secret",
    "label": "Password for 'api_key' on 'codewiki'"
   }
  ],
  "result": {
   "returned": "sk-\u00fcn\u00ef-\u043a\u043b\u044e\u0447-\u9375"
  },
  "step": "get_non_ascii"
 },
 {
  "items": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": ""
   }
  ],
  "requests": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.create_item",
    "content_type": "text/plain",
    "label": "Password for 'api_key' on 'codewiki'",
    "replace": true,
    "secret_type": "str"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "set_empty"
 },
 {
  "items": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": ""
   }
  ],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "call": "Item.get_secret",
    "label": "Password for 'api_key' on 'codewiki'"
   }
  ],
  "result": {
   "returned": ""
  },
  "step": "get_empty"
 },
 {
  "items": [],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Item.delete",
    "label": "Password for 'api_key' on 'codewiki'"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "delete"
 },
 {
  "items": [],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "get_after_delete"
 },
 {
  "items": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "keyring:api_key@codewiki",
    "secret": "sk-from-rust"
   }
  ],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "call": "Item.get_secret",
    "label": "keyring:api_key@codewiki"
   }
  ],
  "result": {
   "returned": "sk-from-rust"
  },
  "step": "get_foreign_item"
 },
 {
  "items": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "keyring:api_key@codewiki",
    "secret": "sk-from-rust"
   },
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": "sk-new"
   }
  ],
  "requests": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.create_item",
    "content_type": "text/plain",
    "label": "Password for 'api_key' on 'codewiki'",
    "replace": true,
    "secret_type": "str"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "set_next_to_foreign_item"
 },
 {
  "items": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "keyring:api_key@codewiki",
    "secret": "sk-from-rust"
   },
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": "sk-new"
   }
  ],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "call": "Item.get_secret",
    "label": "keyring:api_key@codewiki"
   }
  ],
  "result": {
   "returned": "sk-from-rust"
  },
  "step": "get_with_two_items"
 },
 {
  "items": [
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "Password for 'api_key' on 'codewiki'",
    "secret": "sk-new"
   }
  ],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Item.delete",
    "label": "keyring:api_key@codewiki"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "delete_with_two_items"
 },
 {
  "items": [],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "attributes": {
     "application": "Python keyring library",
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Item.delete",
    "label": "Password for 'api_key' on 'codewiki'"
   }
  ],
  "result": {
   "returned": null
  },
  "step": "delete_last_item"
 },
 {
  "items": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "label": "bad",
    "secret": "\\xff\\xfe\u0000bad"
   }
  ],
  "requests": [
   {
    "attributes": {
     "service": "codewiki",
     "username": "api_key"
    },
    "call": "Collection.search_items"
   },
   {
    "call": "Item.get_secret",
    "label": "bad"
   }
  ],
  "result": {
   "is_keyring_error": false,
   "message": "'utf-8' codec can't decode byte 0xff in position 0: invalid start byte",
   "raised": "UnicodeDecodeError"
  },
  "step": "get_not_utf8"
 },
 {
  "items": [],
  "requests": [
   {
    "call": "Collection.unlock"
   }
  ],
  "result": {
   "is_keyring_error": true,
   "message": "Failed to unlock the collection!",
   "raised": "KeyringLocked"
  },
  "step": "get_locked"
 },
 {
  "items": [],
  "requests": [
   {
    "call": "Collection.unlock"
   }
  ],
  "result": {
   "is_keyring_error": true,
   "message": "Failed to unlock the collection!",
   "raised": "KeyringLocked"
  },
  "step": "set_locked"
 },
 {
  "items": [],
  "requests": [
   {
    "call": "Collection.unlock"
   }
  ],
  "result": {
   "is_keyring_error": true,
   "message": "Failed to unlock the collection!",
   "raised": "KeyringLocked"
  },
  "step": "delete_locked"
 }
]
"##;
