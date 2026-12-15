//! Python's exceptions as Rust types: the one definition every module and facade uses.
//!
//! `PyException` is what Python code can ask of any exception (`type(e).__name__` and `str(e)` through
//! `Display`); `AnyError` is what an `except Exception as e` arm holds. `BuiltinError` and `OsError` are the
//! built-in classes. `BaseError` is what `except Exception` does not catch (Ctrl-C, a cancelled task); it is
//! not a `PyException`, so it can never become an `AnyError`. `Raised` carries either on a path an interrupt
//! can pass.

use std::fmt;

/// What Python code can ask of any exception.
pub trait PyException: std::error::Error + Send + Sync + 'static {
    /// `type(e).__name__`
    fn class_name(&self) -> &str;
    /// to find a class again after it travelled as `AnyError`
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync);
}

/// `except Exception as e`: any error of the program. Its Display is `str(e)`.
pub type AnyError = Box<dyn PyException>;

impl<E: PyException> From<E> for AnyError {
    fn from(e: E) -> Self {
        Box::new(e)
    }
}

/// The last line of a traceback: `f"{type(e).__name__}: {e}"`, or the class name alone when `str(e)` is
/// empty (as `traceback.format_exception_only` writes it).
pub fn format_exc(e: &dyn PyException) -> String {
    last_line(e.class_name(), &e.to_string())
}

/// `isinstance(e, T)` on an `AnyError`.
pub fn downcast<T: PyException>(e: &AnyError) -> Option<&T> {
    let inner: &dyn PyException = e.as_ref();
    inner.as_any().downcast_ref::<T>()
}

fn last_line(class_name: &str, text: &str) -> String {
    if text.is_empty() {
        class_name.to_string()
    } else {
        format!("{class_name}: {text}")
    }
}

/// Python's `repr()` of a `str`: the quote it picks, its escapes, and `\udcNN` for a byte that a file name
/// carries as U+10DCNN (decision `text`: the form `os.fsdecode` gives a byte that is not UTF-8).
fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        let cp = c as u32;
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ if c == quote => {
                out.push('\\');
                out.push(c);
            }
            _ if (0x10DC80..=0x10DCFF).contains(&cp) => {
                out.push_str(&format!("\\u{:04x}", cp - 0x10DC80 + 0xDC80));
            }
            _ if is_printable(c) => out.push(c),
            _ if cp < 0x100 => out.push_str(&format!("\\x{cp:02x}")),
            _ if cp < 0x10000 => out.push_str(&format!("\\u{cp:04x}")),
            _ => out.push_str(&format!("\\U{cp:08x}")),
        }
    }
    out.push(quote);
    out
}

/// `str.isprintable()` for one character: false for control characters (Cc), format characters (Cf),
/// private use (Co), non-characters, and separators (Zs, Zl, Zp) other than the ASCII space.
fn is_printable(c: char) -> bool {
    let cp = c as u32;
    if cp == 0x20 {
        return true;
    }
    if cp < 0x20 || (0x7F..=0x9F).contains(&cp) {
        return false;
    }
    if cp < 0xA0 {
        return true;
    }
    const NOT_PRINTABLE: &[(u32, u32)] = &[
        // Zs, Zl, Zp
        (0x00A0, 0x00A0),
        (0x1680, 0x1680),
        (0x2000, 0x200A),
        (0x2028, 0x2029),
        (0x202F, 0x202F),
        (0x205F, 0x205F),
        (0x3000, 0x3000),
        // Cf
        (0x00AD, 0x00AD),
        (0x0600, 0x0605),
        (0x061C, 0x061C),
        (0x06DD, 0x06DD),
        (0x070F, 0x070F),
        (0x0890, 0x0891),
        (0x08E2, 0x08E2),
        (0x180E, 0x180E),
        (0x200B, 0x200F),
        (0x202A, 0x202E),
        (0x2060, 0x2064),
        (0x2066, 0x206F),
        (0xFEFF, 0xFEFF),
        (0xFFF9, 0xFFFB),
        (0x110BD, 0x110BD),
        (0x110CD, 0x110CD),
        (0x13430, 0x1343F),
        (0x1BCA0, 0x1BCA3),
        (0x1D173, 0x1D17A),
        (0xE0001, 0xE0001),
        (0xE0020, 0xE007F),
        // Co
        (0xE000, 0xF8FF),
        (0xF0000, 0xFFFFD),
        (0x100000, 0x10FFFD),
        // non-characters
        (0xFDD0, 0xFDEF),
    ];
    if (cp & 0xFFFE) == 0xFFFE {
        return false;
    }
    !NOT_PRINTABLE
        .iter()
        .any(|&(lo, hi)| (lo..=hi).contains(&cp))
}

/// The built-in exceptions the source raises itself or lets Python raise where the text or the class is
/// seen. Display is `str(e)`: the message; for `KeyError` the `repr` of the key (`'name'`).
#[derive(Debug, Clone, PartialEq)]
pub enum BuiltinError {
    Exception(String),
    ValueError(String),
    RuntimeError(String),
    TypeError(String),
    /// holds the key; Display writes repr(key)
    KeyError(String),
    IndexError(String),
    AttributeError(String),
    NotImplementedError(String),
    AssertionError(String),
    ImportError(String),
    UnicodeDecodeError(String),
    UnicodeEncodeError(String),
    ZeroDivisionError(String),
    /// made by py::recursion: `maximum recursion depth exceeded`
    RecursionError(String),
}

impl BuiltinError {
    /// The text the error was made with (the key itself for `KeyError`, not its repr).
    pub fn message(&self) -> &str {
        match self {
            BuiltinError::Exception(m)
            | BuiltinError::ValueError(m)
            | BuiltinError::RuntimeError(m)
            | BuiltinError::TypeError(m)
            | BuiltinError::KeyError(m)
            | BuiltinError::IndexError(m)
            | BuiltinError::AttributeError(m)
            | BuiltinError::NotImplementedError(m)
            | BuiltinError::AssertionError(m)
            | BuiltinError::ImportError(m)
            | BuiltinError::UnicodeDecodeError(m)
            | BuiltinError::UnicodeEncodeError(m)
            | BuiltinError::ZeroDivisionError(m)
            | BuiltinError::RecursionError(m) => m,
        }
    }
}

impl fmt::Display for BuiltinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuiltinError::KeyError(key) => f.write_str(&repr_str(key)),
            other => f.write_str(other.message()),
        }
    }
}

impl std::error::Error for BuiltinError {}

impl PyException for BuiltinError {
    fn class_name(&self) -> &str {
        match self {
            BuiltinError::Exception(_) => "Exception",
            BuiltinError::ValueError(_) => "ValueError",
            BuiltinError::RuntimeError(_) => "RuntimeError",
            BuiltinError::TypeError(_) => "TypeError",
            BuiltinError::KeyError(_) => "KeyError",
            BuiltinError::IndexError(_) => "IndexError",
            BuiltinError::AttributeError(_) => "AttributeError",
            BuiltinError::NotImplementedError(_) => "NotImplementedError",
            BuiltinError::AssertionError(_) => "AssertionError",
            BuiltinError::ImportError(_) => "ImportError",
            BuiltinError::UnicodeDecodeError(_) => "UnicodeDecodeError",
            BuiltinError::UnicodeEncodeError(_) => "UnicodeEncodeError",
            BuiltinError::ZeroDivisionError(_) => "ZeroDivisionError",
            BuiltinError::RecursionError(_) => "RecursionError",
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// Which subclass of OSError an error is (`class_name()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsErrorClass {
    OSError,
    FileNotFoundError,
    PermissionError,
    FileExistsError,
    IsADirectoryError,
    NotADirectoryError,
    TimeoutError,
    InterruptedError,
    BrokenPipeError,
    ConnectionError,
}

impl OsErrorClass {
    fn name(self) -> &'static str {
        match self {
            OsErrorClass::OSError => "OSError",
            OsErrorClass::FileNotFoundError => "FileNotFoundError",
            OsErrorClass::PermissionError => "PermissionError",
            OsErrorClass::FileExistsError => "FileExistsError",
            OsErrorClass::IsADirectoryError => "IsADirectoryError",
            OsErrorClass::NotADirectoryError => "NotADirectoryError",
            OsErrorClass::TimeoutError => "TimeoutError",
            OsErrorClass::InterruptedError => "InterruptedError",
            OsErrorClass::BrokenPipeError => "BrokenPipeError",
            OsErrorClass::ConnectionError => "ConnectionError",
        }
    }

    /// The subclass Python picks for an errno (its `errno` -> class table), read here from the kind std
    /// gives the same errno. Classes this enum does not name (BlockingIOError, ChildProcessError, ..) stay
    /// `OSError`; the three `Connection*Error` subclasses are `ConnectionError`.
    fn from_kind(kind: std::io::ErrorKind) -> OsErrorClass {
        use std::io::ErrorKind as K;
        match kind {
            K::NotFound => OsErrorClass::FileNotFoundError,
            K::PermissionDenied => OsErrorClass::PermissionError,
            K::AlreadyExists => OsErrorClass::FileExistsError,
            K::IsADirectory => OsErrorClass::IsADirectoryError,
            K::NotADirectory => OsErrorClass::NotADirectoryError,
            K::TimedOut => OsErrorClass::TimeoutError,
            K::Interrupted => OsErrorClass::InterruptedError,
            K::BrokenPipe => OsErrorClass::BrokenPipeError,
            K::ConnectionRefused | K::ConnectionReset | K::ConnectionAborted => {
                OsErrorClass::ConnectionError
            }
            _ => OsErrorClass::OSError,
        }
    }
}

/// `OSError` and its subclasses. Display as Python: `[Errno 2] No such file or directory: 'x'`
/// (`-> 'y'` added for a second name), or the plain message when the source raised it with one
/// (`raise PermissionError(f"Symlink blocked: {target}")`).
#[derive(Debug, Clone, PartialEq)]
pub struct OsError {
    pub class: OsErrorClass,
    pub errno: Option<i32>,
    pub strerror: String,
    pub filename: Option<String>,
    pub filename2: Option<String>,
}

impl OsError {
    /// From a failed std call; the class comes from the error's kind and errno, `strerror` is the OS text
    /// without Rust's ` (os error N)`.
    pub fn from_io(e: &std::io::Error, path: Option<&std::path::Path>) -> OsError {
        let errno = e.raw_os_error();
        let text = e.to_string();
        let strerror = match errno {
            Some(n) => text
                .strip_suffix(&format!(" (os error {n})"))
                .map(str::to_string)
                .unwrap_or(text),
            None => text,
        };
        OsError {
            class: OsErrorClass::from_kind(e.kind()),
            errno,
            strerror,
            filename: path.map(path_text),
            filename2: None,
        }
    }

    pub fn from_io2(
        e: &std::io::Error,
        path: &std::path::Path,
        path2: &std::path::Path,
    ) -> OsError {
        let mut err = OsError::from_io(e, Some(path));
        err.filename2 = Some(path_text(path2));
        err
    }

    /// `raise PermissionError(msg)`, `raise FileNotFoundError(msg)`: a class and a plain message, no errno.
    pub fn with_message(class: OsErrorClass, message: impl Into<String>) -> OsError {
        OsError {
            class,
            errno: None,
            strerror: message.into(),
            filename: None,
            filename2: None,
        }
    }
}

/// `os.fsdecode(path)`: the name itself when it is UTF-8; a byte that is not is kept as U+10DCNN, the form
/// `py::path::to_text` gives (decision `text`), so that `repr` writes it as Python does (`\udcNN`).
fn path_text(path: &std::path::Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let mut out = String::new();
        for chunk in path.as_os_str().as_bytes().utf8_chunks() {
            out.push_str(chunk.valid());
            for &b in chunk.invalid() {
                // 0x10DC00 + a byte >= 0x80 is always a valid code point (U+10DC80..U+10DCFF).
                out.extend(char::from_u32(0x10DC00 + u32::from(b)));
            }
        }
        out
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().into_owned()
    }
}

impl From<std::io::Error> for OsError {
    fn from(e: std::io::Error) -> Self {
        OsError::from_io(&e, None)
    }
}

impl fmt::Display for OsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.errno.is_none() && self.filename.is_none() && self.filename2.is_none() {
            // OSError(msg): str(e) is the message.
            return f.write_str(&self.strerror);
        }
        // Windows: std's raw code is the Windows error, which Python writes as `[WinError N]`.
        let tag = if cfg!(windows) { "WinError" } else { "Errno" };
        match self.errno {
            Some(n) => write!(f, "[{tag} {n}] {}", self.strerror)?,
            None => write!(f, "[Errno None] {}", self.strerror)?,
        }
        match (&self.filename, &self.filename2) {
            (Some(a), Some(b)) => write!(f, ": {} -> {}", repr_str(a), repr_str(b)),
            (Some(a), None) => write!(f, ": {}", repr_str(a)),
            // CPython writes the second name only after a first one.
            (None, _) => Ok(()),
        }
    }
}

impl std::error::Error for OsError {}

impl PyException for OsError {
    fn class_name(&self) -> &str {
        self.class.name()
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// The two classes that are BaseException but not Exception and that arms of the source name: Ctrl-C and
/// a cancelled task (decision `errors`, INTERRUPTS). The String is the message (`""` when Python has none).
/// NOT a `PyException`: it cannot become an `AnyError`, so no `except Exception` arm can take it.
#[derive(Debug, Clone, PartialEq)]
pub enum BaseError {
    KeyboardInterrupt(String),
    CancelledError(String),
}

impl BaseError {
    /// `type(e).__name__`
    pub fn class_name(&self) -> &'static str {
        match self {
            BaseError::KeyboardInterrupt(_) => "KeyboardInterrupt",
            BaseError::CancelledError(_) => "CancelledError",
        }
    }
    pub fn message(&self) -> &str {
        match self {
            BaseError::KeyboardInterrupt(m) | BaseError::CancelledError(m) => m,
        }
    }
}

/// str(e): the message.
impl fmt::Display for BaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for BaseError {}

/// Anything a `raise` gives on a path an interrupt can pass (`except BaseException as e`): the error type of
/// the functions from a place that can make a `BaseError` up to the arm that handles it.
#[derive(Debug)]
pub enum Raised {
    Exception(AnyError),
    Base(BaseError),
}

impl Raised {
    /// type(e).__name__
    pub fn class_name(&self) -> &str {
        match self {
            Raised::Exception(e) => e.class_name(),
            Raised::Base(b) => b.class_name(),
        }
    }

    /// The `except Exception as e` arm: `let e = raised.exception()?;` gives the Exception and passes a
    /// `Base` on to the caller unchanged.
    pub fn exception(self) -> Result<AnyError, Raised> {
        match self {
            Raised::Exception(e) => Ok(e),
            base @ Raised::Base(_) => Err(base),
        }
    }

    /// `except (KeyboardInterrupt, asyncio.CancelledError)`
    pub fn base(&self) -> Option<&BaseError> {
        match self {
            Raised::Base(b) => Some(b),
            Raised::Exception(_) => None,
        }
    }

    /// `except KeyboardInterrupt`
    pub fn is_keyboard_interrupt(&self) -> bool {
        matches!(self, Raised::Base(BaseError::KeyboardInterrupt(_)))
    }
}

/// str(e)
impl fmt::Display for Raised {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Raised::Exception(e) => fmt::Display::fmt(e, f),
            Raised::Base(b) => fmt::Display::fmt(b, f),
        }
    }
}

impl std::error::Error for Raised {}

impl From<AnyError> for Raised {
    fn from(e: AnyError) -> Self {
        Raised::Exception(e)
    }
}

impl<E: PyException> From<E> for Raised {
    fn from(e: E) -> Self {
        Raised::Exception(Box::new(e))
    }
}

impl From<BaseError> for Raised {
    fn from(e: BaseError) -> Self {
        Raised::Base(e)
    }
}

/// `format_exc` for a `Raised` (`KeyboardInterrupt` alone when the message is empty).
pub fn format_exc_raised(e: &Raised) -> String {
    match e {
        Raised::Exception(inner) => format_exc(inner.as_ref()),
        Raised::Base(b) => last_line(b.class_name(), b.message()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_builtin_text_and_class() {
        let e: AnyError = BuiltinError::ValueError("bad value".into()).into();
        assert_eq!(e.class_name(), "ValueError");
        assert_eq!(e.to_string(), "bad value");
        assert_eq!(format_exc(e.as_ref()), "ValueError: bad value");
        let empty = BuiltinError::RuntimeError(String::new());
        assert_eq!(format_exc(&empty), "RuntimeError");
    }

    #[test]
    fn test_key_error_repr() {
        assert_eq!(BuiltinError::KeyError("name".into()).to_string(), "'name'");
        assert_eq!(
            BuiltinError::KeyError("it's".into()).to_string(),
            "\"it's\""
        );
        assert_eq!(
            BuiltinError::KeyError("a'b\"c".into()).to_string(),
            "'a\\'b\"c'"
        );
        assert_eq!(
            BuiltinError::KeyError("a\\b\n\x01é\u{a0}".into()).to_string(),
            "'a\\\\b\\n\\x01é\\xa0'"
        );
        assert_eq!(BuiltinError::KeyError(String::new()).to_string(), "''");
        assert_eq!(BuiltinError::KeyError("k".into()).message(), "k");
    }

    #[test]
    fn test_downcast() {
        let e: AnyError =
            OsError::with_message(OsErrorClass::PermissionError, "Symlink blocked: x").into();
        assert!(downcast::<BuiltinError>(&e).is_none());
        let os = downcast::<OsError>(&e).expect("an OsError was boxed");
        assert_eq!(os.class, OsErrorClass::PermissionError);
        assert_eq!(e.to_string(), "Symlink blocked: x");
        assert_eq!(e.class_name(), "PermissionError");
    }

    #[test]
    fn test_os_error_from_io() {
        let dir = std::env::temp_dir();
        let missing = dir.join("codewiki-no-such-file-py-errors");
        let io = std::fs::read(&missing).expect_err("the file does not exist");
        let e = OsError::from_io(&io, Some(Path::new("x/y.txt")));
        assert_eq!(e.class_name(), "FileNotFoundError");
        assert_eq!(e.errno, Some(2));
        assert_eq!(
            e.to_string(),
            "[Errno 2] No such file or directory: 'x/y.txt'"
        );
        let e2 = OsError::from_io2(&io, Path::new("a"), Path::new("b"));
        assert_eq!(
            e2.to_string(),
            "[Errno 2] No such file or directory: 'a' -> 'b'"
        );
        let bare: OsError = io.into();
        assert_eq!(bare.to_string(), "[Errno 2] No such file or directory");
    }

    #[cfg(unix)]
    #[test]
    fn test_os_error_non_utf8_name() {
        use std::os::unix::ffi::OsStrExt;
        let io = std::io::Error::from_raw_os_error(13);
        let name = std::ffi::OsStr::from_bytes(b"ab\xfe.txt");
        let e = OsError::from_io(&io, Some(Path::new(name)));
        assert_eq!(e.class_name(), "PermissionError");
        assert_eq!(e.filename.as_deref(), Some("ab\u{10DCFE}.txt"));
        assert_eq!(
            e.to_string(),
            "[Errno 13] Permission denied: 'ab\\udcfe.txt'"
        );
    }

    #[test]
    fn test_raised() {
        let r: Raised = BaseError::KeyboardInterrupt(String::new()).into();
        assert!(r.is_keyboard_interrupt());
        assert_eq!(r.class_name(), "KeyboardInterrupt");
        assert_eq!(format_exc_raised(&r), "KeyboardInterrupt");
        let r = r.exception().expect_err("a BaseError is not an Exception");
        assert!(r.base().is_some());

        let c: Raised = BaseError::CancelledError("stop".into()).into();
        assert!(!c.is_keyboard_interrupt());
        assert_eq!(c.to_string(), "stop");
        assert_eq!(format_exc_raised(&c), "CancelledError: stop");

        let x: Raised = BuiltinError::TypeError("t".into()).into();
        assert!(x.base().is_none());
        assert_eq!(format_exc_raised(&x), "TypeError: t");
        let any = x.exception().expect("an Exception");
        assert_eq!(any.class_name(), "TypeError");
        let back: Raised = any.into();
        assert_eq!(back.to_string(), "t");
    }
}
