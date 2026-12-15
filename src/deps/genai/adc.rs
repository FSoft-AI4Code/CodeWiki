//! Private: the port of `google.auth.default(scopes=[cloud-platform])` in front of
//! `google-cloud-auth`'s builders, and the auth headers of Vertex AI.
//!
//! google-cloud-auth's own `Builder::default()` is not used: it reads the process's environment with
//! `std::env` (a test's overlay is not seen), does not know `CLOUDSDK_CONFIG` and gives other error
//! texts. The lookup is done here, in google-auth's order, and the JSON found is handed to the
//! builder of its type.

use std::path::Path;
use std::time::Duration;

use google_cloud_auth::credentials::{
    external_account, external_account_authorized_user, impersonated, mds, service_account,
    user_account, CacheableResource,
};
use reqwest::header::HeaderMap;
use serde_json::Value;

use super::GenaiError;
use crate::py::exceptions::PyException;
use crate::py::logging::Logger;

/// `logging.getLogger("google.auth._default")`.
static DEFAULT_LOGGER: Logger = Logger::new("google.auth._default");
/// `logging.getLogger("google.auth.compute_engine._metadata")`.
static METADATA_LOGGER: Logger = Logger::new("google.auth.compute_engine._metadata");

/// The scope Vertex AI asks for.
pub(super) const CLOUD_PLATFORM_SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
/// The file name of the gcloud credentials.
pub(super) const GCLOUD_ADC_FILE: &str = "application_default_credentials.json";
/// The default address of the metadata server.
pub(super) const GCE_METADATA_DEFAULT_IP: &str = "169.254.169.254";
/// Tries of the metadata server ping.
pub(super) const METADATA_PING_ATTEMPTS: u32 = 3;
/// Time-out of one ping, in seconds.
pub(super) const METADATA_PING_TIMEOUT_SECS: u64 = 3;
/// The text of `DefaultCredentialsError` when nothing is found.
pub(super) const NOT_FOUND_TEXT: &str = "Your default credentials were not found. To set up Application Default Credentials, see https://cloud.google.com/docs/authentication/external/set-up-adc for more information.";
/// The types of a credentials file google-auth knows, in its order.
pub(super) const VALID_TYPES: [&str; 6] = [
    "authorized_user",
    "service_account",
    "external_account",
    "external_account_authorized_user",
    "impersonated_service_account",
    "gdch_service_account",
];
/// The file whose content says whether this is a Compute Engine machine (Linux).
const GCE_PRODUCT_NAME_FILE: &str = "/sys/class/dmi/id/product_name";

/// The credentials found by `default_credentials`. The crate's type stays inside this file.
#[derive(Clone)]
pub(super) struct Credentials {
    inner: google_cloud_auth::credentials::Credentials,
}

impl Credentials {
    /// The auth headers of one request: `authorization`, and `x-goog-user-project` when the
    /// credentials have a quota project. A failed token request is `Credentials{class: "RefreshError"}`.
    pub(super) async fn headers(&self) -> Result<HeaderMap, GenaiError> {
        match self.inner.headers(http::Extensions::new()).await {
            Ok(CacheableResource::New { data, .. }) => Ok(data),
            // No entity tag is sent, so the crate always gives new headers.
            Ok(CacheableResource::NotModified) => Err(refresh_error(
                "the credentials gave no new auth headers".to_string(),
            )),
            Err(e) => Err(refresh_error(e.to_string())),
        }
    }
}

/// `google.auth.default(scopes=[cloud-platform])`: the env file, the gcloud file, the metadata server.
/// Must run inside the side's runtime.
pub(super) async fn default_credentials() -> Result<Credentials, GenaiError> {
    let gcloud_path = gcloud_adc_path();
    // `_get_explicit_environ_credentials`: the gcloud path itself falls through to the gcloud step.
    let explicit = crate::py::env::var("GOOGLE_APPLICATION_CREDENTIALS").unwrap_or_default();
    if !explicit.is_empty() && explicit != gcloud_path {
        return load_credentials_from_file(&explicit);
    }
    // `_get_gcloud_sdk_credentials`: only when it is a file.
    if crate::py::env::absolute(Path::new(&gcloud_path)).is_file() {
        return load_credentials_from_file(&gcloud_path);
    }
    // `_get_gce_credentials`.
    if on_gce().await {
        return metadata_credentials();
    }
    DEFAULT_LOGGER
        .warning("Authentication failed using Compute Engine authentication due to unavailable metadata server.");
    Err(default_credentials_error(NOT_FOUND_TEXT.to_string()))
}

/// `GOOGLE_CLOUD_QUOTA_PROJECT` (`with_quota_project_from_environment`): wins over the file's value.
fn quota_project_from_environment() -> Option<String> {
    crate::py::env::var("GOOGLE_CLOUD_QUOTA_PROJECT").filter(|value| !value.is_empty())
}

/// Applies the quota project of the environment (when there is one) and builds.
macro_rules! build_with_quota {
    ($builder:expr) => {{
        let builder = $builder;
        let builder = match quota_project_from_environment() {
            Some(quota) => builder.with_quota_project_id(quota),
            None => builder,
        };
        builder
            .build()
            .map_err(|e| default_credentials_error(e.to_string()))
    }};
}

/// Loads a credentials file and hands its JSON to the builder of its `type`.
fn load_credentials_from_file(path: &str) -> Result<Credentials, GenaiError> {
    // `os.path.exists`
    if !crate::py::env::absolute(Path::new(path)).exists() {
        return Err(default_credentials_error(format!(
            "File {path} was not found."
        )));
    }
    let text = match crate::py::fs::read_text(Path::new(path), crate::py::text::Errors::Strict) {
        Ok(text) => text,
        // A text that is not UTF-8 fails inside `json.load`: a ValueError, caught as a bad file.
        Err(e) if e.class_name() == "UnicodeDecodeError" => {
            return Err(not_valid_json(path, e.as_ref()))
        }
        Err(e) => {
            return Err(GenaiError::Credentials {
                class: e.class_name().to_string(),
                message: e.to_string(),
            })
        }
    };
    let info = match crate::py::json::loads(&text) {
        Ok(info) => info,
        Err(e) => return Err(not_valid_json(path, &e)),
    };
    load_credentials_from_info(path, info)
}

/// `DefaultCredentialsError("File .. is not a valid json file.", caught_exc)`: Python prints the
/// tuple of the two arguments.
fn not_valid_json(path: &str, caught: &dyn PyException) -> GenaiError {
    let sentence = format!("File {path} is not a valid json file.");
    default_credentials_error(format!(
        "({}, {}({}))",
        crate::py::fmt::repr_str(&sentence),
        caught.class_name(),
        crate::py::fmt::repr_str(&caught.to_string())
    ))
}

/// `_load_credentials_from_info`: the builder of the file's `type`.
fn load_credentials_from_info(path: &str, info: Value) -> Result<Credentials, GenaiError> {
    let kind = match &info {
        Value::Object(map) => map.get("type").cloned(),
        // `info.get("type")` on a value that is not a dict.
        other => {
            return Err(GenaiError::Credentials {
                class: "AttributeError".to_string(),
                message: format!(
                    "'{}' object has no attribute 'get'",
                    python_type_name(other)
                ),
            })
        }
    };
    let scopes = [CLOUD_PLATFORM_SCOPE];
    let built = match kind.as_ref().and_then(Value::as_str) {
        // google-auth loads the file without scopes and `with_scopes_if_required` leaves user
        // credentials so (`requires_scopes` is False): the refresh body has no `scope`.
        Some("authorized_user") => build_with_quota!(user_account::Builder::new(info)),
        Some("service_account") => build_with_quota!(service_account::Builder::new(info)
            .with_access_specifier(service_account::AccessSpecifier::from_scopes(scopes))),
        Some("external_account") => {
            build_with_quota!(external_account::Builder::new(info).with_scopes(scopes))
        }
        Some("external_account_authorized_user") => {
            build_with_quota!(external_account_authorized_user::Builder::new(info))
        }
        Some("impersonated_service_account") => {
            build_with_quota!(impersonated::Builder::new(info).with_scopes(scopes))
        }
        // google-auth needs an audience set by the caller for these; the source never sets one.
        Some("gdch_service_account") => Err(default_credentials_error(
            "credentials type not supported: gdch_service_account, use gdch::Builder directly."
                .to_string(),
        )),
        _ => {
            let shown = match &kind {
                None => "None".to_string(),
                Some(value) => crate::py::fmt::str_value(value),
            };
            let valid = VALID_TYPES
                .iter()
                .map(|t| crate::py::fmt::repr_str(t))
                .collect::<Vec<_>>()
                .join(", ");
            Err(default_credentials_error(format!(
                "The file {path} does not have a valid type. Type is {shown}, expected one of ({valid})."
            )))
        }
    };
    built.map(|inner| Credentials { inner })
}

/// `type(value).__name__` of a JSON value.
fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// The path of the gcloud credentials file (`CLOUDSDK_CONFIG`, else `~/.config/gcloud`, on Windows
/// `%APPDATA%\gcloud`).
fn gcloud_adc_path() -> String {
    let config = match crate::py::env::var("CLOUDSDK_CONFIG") {
        Some(dir) => dir,
        None if cfg!(windows) => match crate::py::env::var("APPDATA") {
            Some(root) => crate::py::path::join(&root, &["gcloud"]),
            None => {
                let drive = crate::py::env::var("SystemDrive").unwrap_or_else(|| "C:".to_string());
                crate::py::path::join(&drive, &["\\", "gcloud"])
            }
        },
        None => crate::py::path::join(&crate::py::path::expanduser("~"), &[".config", "gcloud"]),
    };
    crate::py::path::join(&config, &[GCLOUD_ADC_FILE])
}

/// Whether the program runs on Google Compute Engine (`NO_GCE_CHECK`, the ping, the DMI product name).
async fn on_gce() -> bool {
    if crate::py::env::var("NO_GCE_CHECK").as_deref() == Some("true") {
        return false;
    }
    if ping().await {
        return true;
    }
    if cfg!(windows) {
        return false;
    }
    // `detect_gce_residency_linux`
    match crate::py::fs::read_text(
        Path::new(GCE_PRODUCT_NAME_FILE),
        crate::py::text::Errors::Strict,
    ) {
        Ok(content) => crate::py::text::strip(&content).starts_with("Google"),
        Err(_) => false,
    }
}

/// `_metadata.ping`: up to three GETs of the metadata server's address, 3 s each, with google-auth's
/// exponential back-off between them; a WARNING line for each try that got no answer.
async fn ping() -> bool {
    let ip = crate::py::env::var("GCE_METADATA_IP")
        .unwrap_or_else(|| GCE_METADATA_DEFAULT_IP.to_string());
    let url = format!("http://{ip}");
    // http.client: no proxy, no redirects, no compression.
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(METADATA_PING_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::none())
        .gzip(false)
        .deflate(false)
        .brotli(false)
        .zstd(false)
        .build()
    {
        Ok(client) => client,
        Err(_) => return false,
    };
    let mut wait = 1.0_f64;
    for attempt in 1..=METADATA_PING_ATTEMPTS {
        if attempt > 1 {
            // `ExponentialBackoff`: the wait +- 10 %, then doubled.
            let jitter = wait * 0.1 * (2.0 * super::random_unit() - 1.0);
            tokio::time::sleep(Duration::from_secs_f64(wait + jitter)).await;
            wait *= 2.0;
        }
        match client
            .get(&url)
            .header("metadata-flavor", "Google")
            .send()
            .await
        {
            Ok(response) => {
                let flavor = response
                    .headers()
                    .get("metadata-flavor")
                    .and_then(|value| value.to_str().ok());
                return response.status().as_u16() == 200 && flavor == Some("Google");
            }
            Err(error) => {
                let reason = if error.is_timeout() {
                    "timed out".to_string()
                } else {
                    super::transport_message(&error)
                };
                METADATA_LOGGER.warning(&format!(
                    "Compute Engine Metadata server unavailable on attempt {attempt} of {METADATA_PING_ATTEMPTS}. Reason: {reason}"
                ));
            }
        }
    }
    false
}

/// The credentials of the metadata server (`compute_engine.Credentials`).
fn metadata_credentials() -> Result<Credentials, GenaiError> {
    let mut builder = mds::Builder::default().with_scopes([CLOUD_PLATFORM_SCOPE]);
    let host = crate::py::env::var("GCE_METADATA_HOST")
        .filter(|value| !value.is_empty())
        .or_else(|| crate::py::env::var("GCE_METADATA_ROOT").filter(|value| !value.is_empty()));
    if let Some(host) = host {
        builder = builder.with_endpoint(format!("http://{host}"));
    }
    build_with_quota!(builder).map(|inner| Credentials { inner })
}

/// `DefaultCredentialsError(message)`.
fn default_credentials_error(message: String) -> GenaiError {
    GenaiError::Credentials {
        class: "DefaultCredentialsError".to_string(),
        message,
    }
}

/// `RefreshError(message)`: the token request failed.
fn refresh_error(message: String) -> GenaiError {
    GenaiError::Credentials {
        class: "RefreshError".to_string(),
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error_of(result: Result<Credentials, GenaiError>) -> GenaiError {
        match result {
            Ok(_) => panic!("credentials were found"),
            Err(e) => e,
        }
    }

    fn lookup() -> Result<Credentials, GenaiError> {
        crate::rt::block_on(default_credentials())
    }

    #[test]
    fn test_credentials_error_texts_match_probe_p05() {
        let _env = crate::py::env::isolate();
        let dir = crate::py::fs::mkdtemp("genai-adc-").expect("a temp folder");
        let tmp = crate::py::path::to_text(&dir);
        crate::py::env::set("CLOUDSDK_CONFIG", &format!("{tmp}/gcloud"));
        crate::py::env::set("NO_GCE_CHECK", "true");
        crate::py::env::remove("GOOGLE_CLOUD_QUOTA_PROJECT");
        let write = |name: &str, text: &str| {
            let path = format!("{tmp}/{name}");
            crate::py::fs::write_text(Path::new(&path), text).expect("the file is written");
            path
        };

        // GOOGLE_APPLICATION_CREDENTIALS names a missing file.
        crate::py::env::set(
            "GOOGLE_APPLICATION_CREDENTIALS",
            &format!("{tmp}/missing.json"),
        );
        let e = error_of(lookup());
        assert_eq!(e.class_name(), "DefaultCredentialsError");
        assert_eq!(
            e.to_string(),
            format!("File {tmp}/missing.json was not found.")
        );

        // A file that is not JSON.
        let explicit = write("explicit.json", "not json at all");
        crate::py::env::set("GOOGLE_APPLICATION_CREDENTIALS", &explicit);
        let e = error_of(lookup());
        assert_eq!(e.class_name(), "DefaultCredentialsError");
        assert_eq!(
            e.to_string(),
            format!("('File {tmp}/explicit.json is not a valid json file.', JSONDecodeError('Expecting value: line 1 column 1 (char 0)'))")
        );

        // A file of an unknown type, and one with no type.
        let valid = "('authorized_user', 'service_account', 'external_account', 'external_account_authorized_user', 'impersonated_service_account', 'gdch_service_account')";
        write("explicit.json", r#"{"type": "brand_new_type"}"#);
        let e = error_of(lookup());
        assert_eq!(e.class_name(), "DefaultCredentialsError");
        assert_eq!(
            e.to_string(),
            format!("The file {tmp}/explicit.json does not have a valid type. Type is brand_new_type, expected one of {valid}.")
        );
        write("explicit.json", r#"{"client_id": "x"}"#);
        assert_eq!(
            error_of(lookup()).to_string(),
            format!("The file {tmp}/explicit.json does not have a valid type. Type is None, expected one of {valid}.")
        );

        // An authorized_user file builds (no token is asked for yet).
        write(
            "explicit.json",
            r#"{"type": "authorized_user", "client_id": "id", "client_secret": "secret", "refresh_token": "refresh"}"#,
        );
        assert!(lookup().is_ok());

        // Nothing anywhere: the warning, then the error.
        crate::py::env::remove("GOOGLE_APPLICATION_CREDENTIALS");
        let capture = crate::py::logging::capture();
        let e = error_of(lookup());
        assert_eq!(e.class_name(), "DefaultCredentialsError");
        assert_eq!(e.to_string(), NOT_FOUND_TEXT);
        let warnings: Vec<_> = capture
            .records()
            .into_iter()
            .filter(|r| r.name == "google.auth._default")
            .collect();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].levelname, "WARNING");
        assert_eq!(
            warnings[0].message,
            "Authentication failed using Compute Engine authentication due to unavailable metadata server."
        );

        // The gcloud file of CLOUDSDK_CONFIG is used when it is a file.
        crate::py::fs::makedirs(Path::new(&format!("{tmp}/gcloud")), true)
            .expect("the gcloud folder");
        write(
            "gcloud/application_default_credentials.json",
            r#"{"type": 7}"#,
        );
        assert_eq!(
            error_of(lookup()).to_string(),
            format!("The file {tmp}/gcloud/application_default_credentials.json does not have a valid type. Type is 7, expected one of {valid}.")
        );
        assert_eq!(
            gcloud_adc_path(),
            format!("{tmp}/gcloud/application_default_credentials.json")
        );

        let _ = crate::py::fs::rmtree(&dir, true);
    }
}
