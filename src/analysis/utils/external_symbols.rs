//! `utils/external_symbols.py`: the names of each language's runtime and standard library, and
//! `is_external_symbol`.
use std::collections::BTreeSet;
use std::sync::LazyLock;

use crate::py;

pub static C_EXTERNAL_SYMBOLS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "abort",
        "abs",
        "asctime",
        "assert",
        "atexit",
        "atof",
        "atoi",
        "atol",
        "bsearch",
        "calloc",
        "clock",
        "close",
        "ctime",
        "difftime",
        "exit",
        "fabs",
        "fclose",
        "feof",
        "ferror",
        "fflush",
        "fgetc",
        "fgets",
        "fopen",
        "fprintf",
        "fputc",
        "fputs",
        "fread",
        "free",
        "fseek",
        "ftell",
        "ftruncate",
        "fwrite",
        "getc",
        "getchar",
        "getenv",
        "getline",
        "gmtime",
        "ioctl",
        "isalnum",
        "isalpha",
        "isatty",
        "iscntrl",
        "isdigit",
        "islower",
        "isprint",
        "ispunct",
        "isspace",
        "isupper",
        "isxdigit",
        "localtime",
        "longjmp",
        "malloc",
        "memchr",
        "memcmp",
        "memcpy",
        "memmove",
        "memset",
        "mktime",
        "open",
        "perror",
        "printf",
        "putc",
        "putchar",
        "puts",
        "qsort",
        "rand",
        "read",
        "realloc",
        "remove",
        "rename",
        "rewind",
        "scanf",
        "setjmp",
        "signal",
        "snprintf",
        "sprintf",
        "srand",
        "sscanf",
        "strcat",
        "strchr",
        "strcmp",
        "strcpy",
        "strdup",
        "strerror",
        "strftime",
        "strlen",
        "strncat",
        "strncmp",
        "strncpy",
        "strrchr",
        "strstr",
        "strtod",
        "strtol",
        "strtoul",
        "system",
        "tcgetattr",
        "tcsetattr",
        "time",
        "tolower",
        "toupper",
        "ungetc",
        "va_arg",
        "va_copy",
        "va_end",
        "va_start",
        "vfprintf",
        "vprintf",
        "vsnprintf",
        "vsprintf",
        "write",
    ])
});

pub static CPP_EXTERNAL_SYMBOLS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "abort",
        "abs",
        "append",
        "asctime",
        "assert",
        "at",
        "atexit",
        "atof",
        "atoi",
        "atol",
        "back",
        "basic_string",
        "begin",
        "bsearch",
        "c_str",
        "calloc",
        "capacity",
        "cbegin",
        "cend",
        "cin",
        "clear",
        "clock",
        "close",
        "contains",
        "count",
        "cout",
        "ctime",
        "data",
        "delete",
        "difftime",
        "emplace",
        "emplace_back",
        "empty",
        "end",
        "endl",
        "erase",
        "exception",
        "exit",
        "fabs",
        "fclose",
        "feof",
        "ferror",
        "fflush",
        "fgetc",
        "fgets",
        "find",
        "fopen",
        "forward",
        "fprintf",
        "fputc",
        "fputs",
        "fread",
        "free",
        "front",
        "fseek",
        "ftell",
        "ftruncate",
        "function",
        "fwrite",
        "getc",
        "getchar",
        "getenv",
        "getline",
        "gmtime",
        "initializer_list",
        "insert",
        "ioctl",
        "isalnum",
        "isalpha",
        "isatty",
        "iscntrl",
        "isdigit",
        "islower",
        "isprint",
        "ispunct",
        "isspace",
        "isupper",
        "isxdigit",
        "length",
        "localtime",
        "longjmp",
        "lower_bound",
        "make_pair",
        "make_shared",
        "make_tuple",
        "make_unique",
        "malloc",
        "memchr",
        "memcmp",
        "memcpy",
        "memmove",
        "memset",
        "mktime",
        "move",
        "new",
        "open",
        "optional",
        "pair",
        "perror",
        "pop_back",
        "pop_front",
        "printf",
        "push_back",
        "push_front",
        "putc",
        "putchar",
        "puts",
        "qsort",
        "rand",
        "rbegin",
        "read",
        "realloc",
        "remove",
        "rename",
        "rend",
        "reserve",
        "resize",
        "rewind",
        "scanf",
        "setjmp",
        "shared_ptr",
        "shrink_to_fit",
        "signal",
        "size",
        "snprintf",
        "sprintf",
        "srand",
        "sscanf",
        "static_assert",
        "std",
        "strcat",
        "strchr",
        "strcmp",
        "strcpy",
        "strdup",
        "strerror",
        "strftime",
        "string",
        "string_view",
        "strlen",
        "strncat",
        "strncmp",
        "strncpy",
        "strrchr",
        "strstr",
        "strtod",
        "strtol",
        "strtoul",
        "substr",
        "swap",
        "system",
        "tcgetattr",
        "tcsetattr",
        "time",
        "tolower",
        "toupper",
        "tuple",
        "ungetc",
        "unique_ptr",
        "upper_bound",
        "va_arg",
        "va_copy",
        "va_end",
        "va_start",
        "vector",
        "vfprintf",
        "vprintf",
        "vsnprintf",
        "vsprintf",
        "what",
        "write",
    ])
});

pub static JAVA_EXTERNAL_SYMBOLS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "Appendable",
        "ArithmeticException",
        "ArrayIndexOutOfBoundsException",
        "ArrayStoreException",
        "AssertionError",
        "AutoCloseable",
        "Boolean",
        "Byte",
        "CharSequence",
        "Character",
        "Class",
        "ClassCastException",
        "ClassLoader",
        "ClassNotFoundException",
        "CloneNotSupportedException",
        "Cloneable",
        "Comparable",
        "Deprecated",
        "Double",
        "Enum",
        "Error",
        "Exception",
        "Float",
        "FunctionalInterface",
        "IllegalAccessException",
        "IllegalArgumentException",
        "IllegalStateException",
        "IndexOutOfBoundsException",
        "InstantiationException",
        "Integer",
        "InterruptedException",
        "Iterable",
        "LinkageError",
        "Long",
        "Math",
        "Module",
        "NegativeArraySizeException",
        "NoClassDefFoundError",
        "NoSuchFieldException",
        "NoSuchMethodException",
        "NullPointerException",
        "Number",
        "NumberFormatException",
        "Object",
        "OutOfMemoryError",
        "Override",
        "Package",
        "Process",
        "ProcessBuilder",
        "Readable",
        "Record",
        "ReflectiveOperationException",
        "Runnable",
        "Runtime",
        "RuntimeException",
        "SafeVarargs",
        "SecurityException",
        "Short",
        "StackOverflowError",
        "StackTraceElement",
        "StrictMath",
        "String",
        "StringBuffer",
        "StringBuilder",
        "StringIndexOutOfBoundsException",
        "SuppressWarnings",
        "System",
        "Thread",
        "ThreadGroup",
        "ThreadLocal",
        "Throwable",
        "UnsupportedOperationException",
        "VirtualMachineError",
        "Void",
    ])
});

pub static JAVA_OBJECT_METHODS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "clone",
        "equals",
        "finalize",
        "getClass",
        "hashCode",
        "notify",
        "notifyAll",
        "toString",
        "wait",
    ])
});

pub static CSHARP_OBJECT_METHODS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "Equals",
        "Finalize",
        "GetHashCode",
        "GetType",
        "MemberwiseClone",
        "ReferenceEquals",
        "ToString",
    ])
});

pub static CSHARP_EXTERNAL_SYMBOLS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "Action",
        "Activator",
        "AggregateException",
        "ApplicationException",
        "ArgumentException",
        "ArgumentNullException",
        "ArgumentOutOfRangeException",
        "Array",
        "Attribute",
        "BinaryReader",
        "BinaryWriter",
        "BitConverter",
        "Buffer",
        "CancellationToken",
        "CancellationTokenSource",
        "Comparer",
        "Comparison",
        "Console",
        "Convert",
        "DateTime",
        "DateTimeOffset",
        "Dictionary",
        "Directory",
        "DirectoryInfo",
        "Enum",
        "Enumerable",
        "Environment",
        "EqualityComparer",
        "EventArgs",
        "EventHandler",
        "Exception",
        "File",
        "FileInfo",
        "FileStream",
        "FormatException",
        "Func",
        "GC",
        "Guid",
        "HashSet",
        "HttpClient",
        "HttpContent",
        "HttpRequestMessage",
        "HttpResponseMessage",
        "IAsyncDisposable",
        "ICloneable",
        "ICollection",
        "IComparable",
        "IDictionary",
        "IDisposable",
        "IEnumerable",
        "IEnumerator",
        "IEquatable",
        "IFormatProvider",
        "IFormattable",
        "IGrouping",
        "IList",
        "IOrderedEnumerable",
        "IQueryable",
        "IReadOnlyCollection",
        "IReadOnlyDictionary",
        "IReadOnlyList",
        "ISet",
        "Index",
        "IndexOutOfRangeException",
        "Interlocked",
        "InvalidCastException",
        "InvalidOperationException",
        "KeyNotFoundException",
        "KeyValuePair",
        "Lazy",
        "LinkedList",
        "List",
        "Math",
        "Memory",
        "MemoryStream",
        "Monitor",
        "Mutex",
        "NotImplementedException",
        "NotSupportedException",
        "NullReferenceException",
        "Nullable",
        "Object",
        "ObjectDisposedException",
        "OperationCanceledException",
        "OverflowException",
        "Path",
        "Predicate",
        "Queue",
        "Random",
        "Range",
        "ReadOnlySpan",
        "SemaphoreSlim",
        "SortedDictionary",
        "SortedList",
        "SortedSet",
        "Span",
        "Stack",
        "Stream",
        "StreamReader",
        "StreamWriter",
        "String",
        "StringBuilder",
        "SystemException",
        "Task",
        "TaskCompletionSource",
        "TextReader",
        "TextWriter",
        "Thread",
        "TimeSpan",
        "TimeoutException",
        "Tuple",
        "Type",
        "Uri",
        "ValueTask",
        "ValueTuple",
        "Version",
    ])
});

pub static CPP_STANDARD_HEADERS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "algorithm",
        "array",
        "chrono",
        "cmath",
        "cstdint",
        "cstdio",
        "cstdlib",
        "cstring",
        "exception",
        "functional",
        "initializer_list",
        "iostream",
        "limits",
        "map",
        "memory",
        "optional",
        "ostream",
        "sstream",
        "stdexcept",
        "string",
        "string_view",
        "tuple",
        "type_traits",
        "utility",
        "vector",
    ])
});

pub static PYTHON_BUILTINS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "ArithmeticError",
        "AssertionError",
        "AttributeError",
        "BaseException",
        "BaseExceptionGroup",
        "BlockingIOError",
        "BrokenPipeError",
        "BufferError",
        "BytesWarning",
        "ChildProcessError",
        "ConnectionAbortedError",
        "ConnectionError",
        "ConnectionRefusedError",
        "ConnectionResetError",
        "DeprecationWarning",
        "EOFError",
        "Ellipsis",
        "EncodingWarning",
        "EnvironmentError",
        "Exception",
        "ExceptionGroup",
        "False",
        "FileExistsError",
        "FileNotFoundError",
        "FloatingPointError",
        "FutureWarning",
        "GeneratorExit",
        "IOError",
        "ImportError",
        "ImportWarning",
        "IndentationError",
        "IndexError",
        "InterruptedError",
        "IsADirectoryError",
        "KeyError",
        "KeyboardInterrupt",
        "LookupError",
        "MemoryError",
        "ModuleNotFoundError",
        "NameError",
        "None",
        "NotADirectoryError",
        "NotImplemented",
        "NotImplementedError",
        "OSError",
        "OverflowError",
        "PendingDeprecationWarning",
        "PermissionError",
        "ProcessLookupError",
        "RecursionError",
        "ReferenceError",
        "ResourceWarning",
        "RuntimeError",
        "RuntimeWarning",
        "StopAsyncIteration",
        "StopIteration",
        "SyntaxError",
        "SyntaxWarning",
        "SystemError",
        "SystemExit",
        "TabError",
        "TimeoutError",
        "True",
        "TypeError",
        "UnboundLocalError",
        "UnicodeDecodeError",
        "UnicodeEncodeError",
        "UnicodeError",
        "UnicodeTranslateError",
        "UnicodeWarning",
        "UserWarning",
        "ValueError",
        "Warning",
        "ZeroDivisionError",
        "__build_class__",
        "__debug__",
        "__doc__",
        "__import__",
        "__loader__",
        "__name__",
        "__package__",
        "__spec__",
        "abs",
        "aiter",
        "all",
        "anext",
        "any",
        "ascii",
        "bin",
        "bool",
        "breakpoint",
        "bytearray",
        "bytes",
        "callable",
        "chr",
        "classmethod",
        "compile",
        "complex",
        "copyright",
        "credits",
        "delattr",
        "dict",
        "dir",
        "divmod",
        "enumerate",
        "eval",
        "exec",
        "exit",
        "filter",
        "float",
        "format",
        "frozenset",
        "getattr",
        "globals",
        "hasattr",
        "hash",
        "help",
        "hex",
        "id",
        "input",
        "int",
        "isinstance",
        "issubclass",
        "iter",
        "len",
        "license",
        "list",
        "locals",
        "map",
        "max",
        "memoryview",
        "min",
        "next",
        "object",
        "oct",
        "open",
        "ord",
        "pow",
        "print",
        "property",
        "quit",
        "range",
        "repr",
        "reversed",
        "round",
        "set",
        "setattr",
        "slice",
        "sorted",
        "staticmethod",
        "str",
        "sum",
        "super",
        "tuple",
        "type",
        "vars",
        "zip",
    ])
});

pub static PYTHON_STDLIB_MODULES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "__future__",
        "_abc",
        "_aix_support",
        "_ast",
        "_asyncio",
        "_bisect",
        "_blake2",
        "_bz2",
        "_codecs",
        "_codecs_cn",
        "_codecs_hk",
        "_codecs_iso2022",
        "_codecs_jp",
        "_codecs_kr",
        "_codecs_tw",
        "_collections",
        "_collections_abc",
        "_compat_pickle",
        "_compression",
        "_contextvars",
        "_crypt",
        "_csv",
        "_ctypes",
        "_curses",
        "_curses_panel",
        "_datetime",
        "_dbm",
        "_decimal",
        "_elementtree",
        "_frozen_importlib",
        "_frozen_importlib_external",
        "_functools",
        "_gdbm",
        "_hashlib",
        "_heapq",
        "_imp",
        "_io",
        "_json",
        "_locale",
        "_lsprof",
        "_lzma",
        "_markupbase",
        "_md5",
        "_msi",
        "_multibytecodec",
        "_multiprocessing",
        "_opcode",
        "_operator",
        "_osx_support",
        "_overlapped",
        "_pickle",
        "_posixshmem",
        "_posixsubprocess",
        "_py_abc",
        "_pydatetime",
        "_pydecimal",
        "_pyio",
        "_pylong",
        "_queue",
        "_random",
        "_scproxy",
        "_sha1",
        "_sha2",
        "_sha3",
        "_signal",
        "_sitebuiltins",
        "_socket",
        "_sqlite3",
        "_sre",
        "_ssl",
        "_stat",
        "_statistics",
        "_string",
        "_strptime",
        "_struct",
        "_symtable",
        "_thread",
        "_threading_local",
        "_tkinter",
        "_tokenize",
        "_tracemalloc",
        "_typing",
        "_uuid",
        "_warnings",
        "_weakref",
        "_weakrefset",
        "_winapi",
        "_wmi",
        "_zoneinfo",
        "abc",
        "aifc",
        "antigravity",
        "argparse",
        "array",
        "ast",
        "asyncio",
        "atexit",
        "audioop",
        "base64",
        "bdb",
        "binascii",
        "bisect",
        "builtins",
        "bz2",
        "cProfile",
        "calendar",
        "cgi",
        "cgitb",
        "chunk",
        "cmath",
        "cmd",
        "code",
        "codecs",
        "codeop",
        "collections",
        "colorsys",
        "compileall",
        "concurrent",
        "configparser",
        "contextlib",
        "contextvars",
        "copy",
        "copyreg",
        "crypt",
        "csv",
        "ctypes",
        "curses",
        "dataclasses",
        "datetime",
        "dbm",
        "decimal",
        "difflib",
        "dis",
        "doctest",
        "email",
        "encodings",
        "ensurepip",
        "enum",
        "errno",
        "faulthandler",
        "fcntl",
        "filecmp",
        "fileinput",
        "fnmatch",
        "fractions",
        "ftplib",
        "functools",
        "gc",
        "genericpath",
        "getopt",
        "getpass",
        "gettext",
        "glob",
        "graphlib",
        "grp",
        "gzip",
        "hashlib",
        "heapq",
        "hmac",
        "html",
        "http",
        "idlelib",
        "imaplib",
        "imghdr",
        "importlib",
        "inspect",
        "io",
        "ipaddress",
        "itertools",
        "json",
        "keyword",
        "lib2to3",
        "linecache",
        "locale",
        "logging",
        "lzma",
        "mailbox",
        "mailcap",
        "marshal",
        "math",
        "mimetypes",
        "mmap",
        "modulefinder",
        "msilib",
        "msvcrt",
        "multiprocessing",
        "netrc",
        "nis",
        "nntplib",
        "nt",
        "ntpath",
        "nturl2path",
        "numbers",
        "opcode",
        "operator",
        "optparse",
        "os",
        "ossaudiodev",
        "pathlib",
        "pdb",
        "pickle",
        "pickletools",
        "pipes",
        "pkgutil",
        "platform",
        "plistlib",
        "poplib",
        "posix",
        "posixpath",
        "pprint",
        "profile",
        "pstats",
        "pty",
        "pwd",
        "py_compile",
        "pyclbr",
        "pydoc",
        "pydoc_data",
        "pyexpat",
        "queue",
        "quopri",
        "random",
        "re",
        "readline",
        "reprlib",
        "resource",
        "rlcompleter",
        "runpy",
        "sched",
        "secrets",
        "select",
        "selectors",
        "shelve",
        "shlex",
        "shutil",
        "signal",
        "site",
        "smtplib",
        "sndhdr",
        "socket",
        "socketserver",
        "spwd",
        "sqlite3",
        "sre_compile",
        "sre_constants",
        "sre_parse",
        "ssl",
        "stat",
        "statistics",
        "string",
        "stringprep",
        "struct",
        "subprocess",
        "sunau",
        "symtable",
        "sys",
        "sysconfig",
        "syslog",
        "tabnanny",
        "tarfile",
        "telnetlib",
        "tempfile",
        "termios",
        "textwrap",
        "this",
        "threading",
        "time",
        "timeit",
        "tkinter",
        "token",
        "tokenize",
        "tomllib",
        "trace",
        "traceback",
        "tracemalloc",
        "tty",
        "turtle",
        "turtledemo",
        "types",
        "typing",
        "unicodedata",
        "unittest",
        "urllib",
        "uu",
        "uuid",
        "venv",
        "warnings",
        "wave",
        "weakref",
        "webbrowser",
        "winreg",
        "winsound",
        "wsgiref",
        "xdrlib",
        "xml",
        "xmlrpc",
        "zipapp",
        "zipfile",
        "zipimport",
        "zlib",
        "zoneinfo",
    ])
});

pub static PYTHON_OBJECT_METHODS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "__add__",
        "__and__",
        "__buffer__",
        "__bytes__",
        "__class__",
        "__class_getitem__",
        "__contains__",
        "__delattr__",
        "__delitem__",
        "__dir__",
        "__doc__",
        "__eq__",
        "__format__",
        "__ge__",
        "__getattribute__",
        "__getitem__",
        "__getnewargs__",
        "__getstate__",
        "__gt__",
        "__hash__",
        "__iadd__",
        "__iand__",
        "__imul__",
        "__init__",
        "__init_subclass__",
        "__ior__",
        "__isub__",
        "__iter__",
        "__ixor__",
        "__le__",
        "__len__",
        "__lt__",
        "__mod__",
        "__mul__",
        "__ne__",
        "__new__",
        "__or__",
        "__rand__",
        "__reduce__",
        "__reduce_ex__",
        "__repr__",
        "__reversed__",
        "__rmod__",
        "__rmul__",
        "__ror__",
        "__rsub__",
        "__rxor__",
        "__setattr__",
        "__setitem__",
        "__sizeof__",
        "__str__",
        "__sub__",
        "__subclasshook__",
        "__xor__",
        "add",
        "append",
        "capitalize",
        "casefold",
        "center",
        "clear",
        "copy",
        "count",
        "decode",
        "difference",
        "difference_update",
        "discard",
        "encode",
        "endswith",
        "expandtabs",
        "extend",
        "find",
        "format",
        "format_map",
        "fromhex",
        "fromkeys",
        "get",
        "hex",
        "index",
        "insert",
        "intersection",
        "intersection_update",
        "isalnum",
        "isalpha",
        "isascii",
        "isdecimal",
        "isdigit",
        "isdisjoint",
        "isidentifier",
        "islower",
        "isnumeric",
        "isprintable",
        "isspace",
        "issubset",
        "issuperset",
        "istitle",
        "isupper",
        "items",
        "join",
        "keys",
        "ljust",
        "lower",
        "lstrip",
        "maketrans",
        "partition",
        "pop",
        "popitem",
        "remove",
        "removeprefix",
        "removesuffix",
        "replace",
        "reverse",
        "rfind",
        "rindex",
        "rjust",
        "rpartition",
        "rsplit",
        "rstrip",
        "setdefault",
        "sort",
        "split",
        "splitlines",
        "startswith",
        "strip",
        "swapcase",
        "symmetric_difference",
        "symmetric_difference_update",
        "title",
        "translate",
        "union",
        "update",
        "upper",
        "values",
        "zfill",
    ])
});

pub static JS_TS_GLOBAL_OBJECTS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "AbortController",
        "AbortSignal",
        "AggregateError",
        "Array",
        "ArrayBuffer",
        "Atomics",
        "BigInt",
        "BigInt64Array",
        "BigUint64Array",
        "Blob",
        "Boolean",
        "Buffer",
        "CustomEvent",
        "DataView",
        "Date",
        "Element",
        "Error",
        "EvalError",
        "Event",
        "EventTarget",
        "File",
        "FileReader",
        "Float32Array",
        "Float64Array",
        "FormData",
        "HTMLElement",
        "Headers",
        "Int16Array",
        "Int32Array",
        "Int8Array",
        "Intl",
        "JSON",
        "Map",
        "Math",
        "Node",
        "Number",
        "Object",
        "Promise",
        "Proxy",
        "RangeError",
        "ReferenceError",
        "Reflect",
        "RegExp",
        "Request",
        "Response",
        "Set",
        "SharedArrayBuffer",
        "String",
        "Symbol",
        "SyntaxError",
        "TextDecoder",
        "TextEncoder",
        "TypeError",
        "URIError",
        "URL",
        "URLSearchParams",
        "Uint16Array",
        "Uint32Array",
        "Uint8Array",
        "Uint8ClampedArray",
        "WeakMap",
        "WeakRef",
        "WeakSet",
        "WebSocket",
        "XMLHttpRequest",
        "console",
        "crypto",
        "document",
        "exports",
        "globalThis",
        "history",
        "localStorage",
        "location",
        "module",
        "navigator",
        "performance",
        "process",
        "screen",
        "sessionStorage",
        "window",
    ])
});

pub static JS_TS_GLOBAL_FUNCTIONS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "alert",
        "atob",
        "btoa",
        "cancelAnimationFrame",
        "clearImmediate",
        "clearInterval",
        "clearTimeout",
        "confirm",
        "decodeURI",
        "decodeURIComponent",
        "encodeURI",
        "encodeURIComponent",
        "escape",
        "eval",
        "fetch",
        "isFinite",
        "isNaN",
        "parseFloat",
        "parseInt",
        "prompt",
        "queueMicrotask",
        "requestAnimationFrame",
        "require",
        "setImmediate",
        "setInterval",
        "setTimeout",
        "structuredClone",
        "unescape",
    ])
});

pub static JS_TS_PROTOTYPE_METHODS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "add",
        "apply",
        "at",
        "bind",
        "call",
        "catch",
        "charAt",
        "charCodeAt",
        "clear",
        "codePointAt",
        "concat",
        "constructor",
        "copyWithin",
        "delete",
        "endsWith",
        "entries",
        "every",
        "exec",
        "fill",
        "filter",
        "finally",
        "find",
        "findIndex",
        "findLast",
        "findLastIndex",
        "flat",
        "flatMap",
        "forEach",
        "get",
        "has",
        "hasOwnProperty",
        "includes",
        "indexOf",
        "isPrototypeOf",
        "join",
        "keys",
        "lastIndexOf",
        "localeCompare",
        "map",
        "match",
        "matchAll",
        "normalize",
        "padEnd",
        "padStart",
        "pop",
        "propertyIsEnumerable",
        "push",
        "reduce",
        "reduceRight",
        "repeat",
        "replace",
        "replaceAll",
        "reverse",
        "search",
        "set",
        "shift",
        "slice",
        "some",
        "sort",
        "splice",
        "split",
        "startsWith",
        "substr",
        "substring",
        "test",
        "then",
        "toExponential",
        "toFixed",
        "toLocaleLowerCase",
        "toLocaleString",
        "toLocaleUpperCase",
        "toLowerCase",
        "toPrecision",
        "toReversed",
        "toSorted",
        "toSpliced",
        "toString",
        "toUpperCase",
        "trim",
        "trimEnd",
        "trimStart",
        "unshift",
        "valueOf",
        "values",
        "with",
    ])
});

pub static NON_MACRO_UPPER: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    BTreeSet::from([
        "EOF",
        "EXIT_FAILURE",
        "EXIT_SUCCESS",
        "FALSE",
        "NULL",
        "TRUE",
    ])
});

/// `_ALL_CAPS_RE`
static ALL_CAPS_RE: LazyLock<py::re::Pattern> =
    LazyLock::new(|| py::re::pattern(r"^[A-Z][A-Z0-9_]*$", py::re::NONE));

/// An ALL_CAPS name (`^[A-Z][A-Z0-9_]*$` by Python's `re.match`, so a final `\n` is allowed) of 4 or
/// more code points or with a `_`, that is not in `NON_MACRO_UPPER`. "" is false.
///
/// By C/C++ naming such a name reads as a macro, not a function or type; it is asked only after
/// project resolution had its chance.
pub fn is_macro_name(token: &str) -> bool {
    if token.is_empty() || ALL_CAPS_RE.match_(token).is_none() {
        return false;
    }
    (py::text::char_len(token) >= 4 || token.contains('_')) && !NON_MACRO_UPPER.contains(token)
}

/// The part after the last `sep` (`s.split(sep)[-1]`).
fn last_part<'a>(s: &'a str, sep: &str) -> &'a str {
    match s.rfind(sep) {
        Some(i) => &s[i + sep.len()..],
        None => s,
    }
}

/// The part before the first `sep` (`s.split(sep)[0]`).
fn first_part<'a>(s: &'a str, sep: &str) -> &'a str {
    match s.find(sep) {
        Some(i) => &s[..i],
        None => s,
    }
}

/// The bare name of an id, a qualified name or a call target, by the source's steps in its order.
pub fn normalize_symbol(symbol: &str) -> String {
    if symbol.is_empty() {
        return String::new();
    }
    let mut normalized = py::text::strip(symbol);
    if normalized.contains("::") && !normalized.starts_with("std::") {
        normalized = last_part(normalized, "::");
    }
    normalized = first_part(normalized, "(");
    normalized = py::text::strip_chars(normalized, "&*[] ");
    normalized = last_part(normalized, ".");
    normalized = last_part(normalized, "::");
    normalized.to_string()
}

/// Is the callee a known name of the language's runtime or standard library?
///
/// First the namespace prefixes (`java.`, `javax.`, `jdk.`, `sun.`, `std::`), true for any project;
/// then the language's own sets. `language` is `None` where Python has `None`.
pub fn is_external_symbol(language: Option<&str>, symbol: &str) -> bool {
    if symbol.is_empty() {
        return false;
    }
    if ["java.", "javax.", "jdk.", "sun."]
        .iter()
        .any(|p| symbol.starts_with(p))
    {
        return true;
    }
    if symbol.starts_with("std::") {
        return true;
    }
    match language {
        Some("java") => {
            if symbol.contains('.') {
                return false;
            }
            JAVA_EXTERNAL_SYMBOLS.contains(symbol)
        }
        Some("csharp") => {
            // `System.` / `Microsoft.` stay inside the csharp branch: another language can own a
            // `System.*` symbol.
            if symbol.starts_with("System.") || symbol.starts_with("Microsoft.") {
                return true;
            }
            if symbol.contains('.') {
                return false;
            }
            CSHARP_EXTERNAL_SYMBOLS.contains(symbol)
        }
        Some("python") => {
            // The head of a dotted name is the module (`os.path.relpath`).
            if symbol.contains('.') {
                return PYTHON_STDLIB_MODULES.contains(first_part(symbol, "."));
            }
            PYTHON_BUILTINS.contains(symbol) || PYTHON_STDLIB_MODULES.contains(symbol)
        }
        Some("javascript") | Some("typescript") => {
            if symbol.contains('.') {
                let head = first_part(symbol, ".");
                let tail = last_part(symbol, ".");
                return JS_TS_GLOBAL_OBJECTS.contains(head)
                    || JS_TS_PROTOTYPE_METHODS.contains(tail);
            }
            JS_TS_GLOBAL_FUNCTIONS.contains(symbol) || JS_TS_GLOBAL_OBJECTS.contains(symbol)
        }
        _ => {
            let normalized = normalize_symbol(symbol);
            match language {
                Some("cpp") => CPP_EXTERNAL_SYMBOLS.contains(normalized.as_str()),
                Some("c") => C_EXTERNAL_SYMBOLS.contains(normalized.as_str()),
                _ => false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cases run on the old code (CPython 3.12).
    #[test]
    fn test_is_macro_name() {
        assert!(!is_macro_name(""), "{:?}", "");
        assert!(!is_macro_name("A"), "{:?}", "A");
        assert!(!is_macro_name("ABC"), "{:?}", "ABC");
        assert!(is_macro_name("ABCD"), "{:?}", "ABCD");
        assert!(is_macro_name("AB_"), "{:?}", "AB_");
        assert!(is_macro_name("ABCD\n"), "{:?}", "ABCD\n");
        assert!(is_macro_name("ABC\n"), "{:?}", "ABC\n");
        assert!(!is_macro_name("NULL"), "{:?}", "NULL");
        assert!(!is_macro_name("EOF"), "{:?}", "EOF");
        assert!(!is_macro_name("EXIT_FAILURE"), "{:?}", "EXIT_FAILURE");
        assert!(is_macro_name("A1_"), "{:?}", "A1_");
        assert!(!is_macro_name("1ABC"), "{:?}", "1ABC");
        assert!(!is_macro_name("AbCD"), "{:?}", "AbCD");
        assert!(is_macro_name("MAX_SIZE"), "{:?}", "MAX_SIZE");
        assert!(!is_macro_name("_ABC"), "{:?}", "_ABC");
        assert!(!is_macro_name("ÄBCD"), "{:?}", "ÄBCD");
        assert!(!is_macro_name("ABCD "), "{:?}", "ABCD ");
    }

    #[test]
    fn test_normalize_symbol() {
        assert_eq!(normalize_symbol(""), "");
        assert_eq!(normalize_symbol("  foo  "), "foo");
        assert_eq!(normalize_symbol("ns::Foo::bar(int)"), "bar");
        assert_eq!(normalize_symbol("std::vector<int>::push_back"), "push_back");
        assert_eq!(normalize_symbol("obj.method()"), "method");
        assert_eq!(normalize_symbol("&*ptr[]"), "ptr");
        assert_eq!(normalize_symbol("a.b::c"), "c");
        assert_eq!(normalize_symbol("\u{1c}foo\u{1f}"), "foo");
        assert_eq!(normalize_symbol("std::move"), "move");
        assert_eq!(normalize_symbol("Foo::Bar.baz"), "baz");
        assert_eq!(normalize_symbol("(x)"), "");
        assert_eq!(normalize_symbol("x(y).z"), "x");
        assert_eq!(normalize_symbol("[]&"), "");
    }

    /// Cases run on the old code (CPython 3.12).
    #[test]
    fn test_is_external_symbol_by_language() {
        assert!(
            is_external_symbol(None, "java.util.List"),
            "{:?}",
            ("None", "java.util.List")
        );
        assert!(
            is_external_symbol(None, "std::cout"),
            "{:?}",
            ("None", "std::cout")
        );
        assert!(
            !is_external_symbol(None, "printf"),
            "{:?}",
            ("None", "printf")
        );
        assert!(
            is_external_symbol(Some("java"), "String"),
            "{:?}",
            ("java", "String")
        );
        assert!(
            !is_external_symbol(Some("java"), "a.String"),
            "{:?}",
            ("java", "a.String")
        );
        assert!(
            is_external_symbol(Some("java"), "javax.x"),
            "{:?}",
            ("java", "javax.x")
        );
        assert!(
            is_external_symbol(Some("csharp"), "System.Console.WriteLine"),
            "{:?}",
            ("csharp", "System.Console.WriteLine")
        );
        assert!(
            is_external_symbol(Some("csharp"), "Microsoft.X"),
            "{:?}",
            ("csharp", "Microsoft.X")
        );
        assert!(
            is_external_symbol(Some("csharp"), "Console"),
            "{:?}",
            ("csharp", "Console")
        );
        assert!(
            !is_external_symbol(Some("csharp"), "a.Console"),
            "{:?}",
            ("csharp", "a.Console")
        );
        assert!(
            !is_external_symbol(Some("csharp"), "ToString"),
            "{:?}",
            ("csharp", "ToString")
        );
        assert!(
            is_external_symbol(Some("python"), "os.path.join"),
            "{:?}",
            ("python", "os.path.join")
        );
        assert!(
            is_external_symbol(Some("python"), "len"),
            "{:?}",
            ("python", "len")
        );
        assert!(
            is_external_symbol(Some("python"), "json"),
            "{:?}",
            ("python", "json")
        );
        assert!(
            !is_external_symbol(Some("python"), "foo.bar"),
            "{:?}",
            ("python", "foo.bar")
        );
        assert!(
            is_external_symbol(Some("python"), "__build_class__"),
            "{:?}",
            ("python", "__build_class__")
        );
        assert!(
            is_external_symbol(Some("javascript"), "console.log"),
            "{:?}",
            ("javascript", "console.log")
        );
        assert!(
            is_external_symbol(Some("typescript"), "x.map"),
            "{:?}",
            ("typescript", "x.map")
        );
        assert!(
            is_external_symbol(Some("javascript"), "parseInt"),
            "{:?}",
            ("javascript", "parseInt")
        );
        assert!(
            is_external_symbol(Some("javascript"), "Promise"),
            "{:?}",
            ("javascript", "Promise")
        );
        assert!(
            !is_external_symbol(Some("javascript"), "map"),
            "{:?}",
            ("javascript", "map")
        );
        assert!(
            is_external_symbol(Some("cpp"), "std::vector"),
            "{:?}",
            ("cpp", "std::vector")
        );
        assert!(
            is_external_symbol(Some("cpp"), "ns::vector"),
            "{:?}",
            ("cpp", "ns::vector")
        );
        assert!(
            is_external_symbol(Some("cpp"), "obj.push_back(x)"),
            "{:?}",
            ("cpp", "obj.push_back(x)")
        );
        assert!(
            is_external_symbol(Some("c"), "printf(\"x\")"),
            "{:?}",
            ("c", "printf(\"x\")")
        );
        assert!(
            !is_external_symbol(Some("c"), "myfunc"),
            "{:?}",
            ("c", "myfunc")
        );
        assert!(
            !is_external_symbol(Some("go"), "fmt.Println"),
            "{:?}",
            ("go", "fmt.Println")
        );
        assert!(
            !is_external_symbol(Some("rust"), "println"),
            "{:?}",
            ("rust", "println")
        );
        assert!(
            !is_external_symbol(Some("javascript"), ""),
            "{:?}",
            ("javascript", "")
        );
        assert!(
            is_external_symbol(Some("c"), "  &*malloc[] "),
            "{:?}",
            ("c", "  &*malloc[] ")
        );
        assert!(
            !is_external_symbol(Some("JAVA"), "String"),
            "{:?}",
            ("JAVA", "String")
        );
    }

    /// The three sets Python computes from the interpreter, written out from CPython 3.12.
    #[test]
    fn test_python_tables_match_cpython_312() {
        assert_eq!(PYTHON_BUILTINS.len(), 157);
        assert_eq!(PYTHON_STDLIB_MODULES.len(), 301);
        assert_eq!(PYTHON_OBJECT_METHODS.len(), 133);
        for name in [
            "__build_class__",
            "__doc__",
            "exit",
            "quit",
            "help",
            "print",
            "len",
            "ExceptionGroup",
        ] {
            assert!(PYTHON_BUILTINS.contains(name), "{name}");
        }
        for name in [
            "os",
            "sys",
            "json",
            "tomllib",
            "_abc",
            "__future__",
            "asyncio",
        ] {
            assert!(PYTHON_STDLIB_MODULES.contains(name), "{name}");
        }
        for name in [
            "__init__",
            "removeprefix",
            "fromkeys",
            "isdisjoint",
            "hex",
            "__class_getitem__",
        ] {
            assert!(PYTHON_OBJECT_METHODS.contains(name), "{name}");
        }
        assert!(!PYTHON_STDLIB_MODULES.contains("distutils"));
        // The other sets, entry for entry as the source (a name twice is one entry).
        assert_eq!(C_EXTERNAL_SYMBOLS.len(), 110);
        assert_eq!(CPP_EXTERNAL_SYMBOLS.len(), 171);
        assert!(C_EXTERNAL_SYMBOLS.is_subset(&CPP_EXTERNAL_SYMBOLS));
        assert_eq!(JAVA_EXTERNAL_SYMBOLS.len(), 74);
        assert_eq!(JAVA_OBJECT_METHODS.len(), 9);
        assert_eq!(CSHARP_OBJECT_METHODS.len(), 7);
        assert_eq!(CSHARP_EXTERNAL_SYMBOLS.len(), 116);
        assert_eq!(CPP_STANDARD_HEADERS.len(), 25);
        assert_eq!(JS_TS_GLOBAL_OBJECTS.len(), 80);
        assert_eq!(JS_TS_GLOBAL_FUNCTIONS.len(), 28);
        assert_eq!(JS_TS_PROTOTYPE_METHODS.len(), 85);
        assert_eq!(NON_MACRO_UPPER.len(), 6);
    }
}
