//! The `codewiki` program (`codewiki/__main__.py` and the installed script `codewiki.cli.main:cli`).

use std::path::Path;

use codewiki::deps::{click, dotenv};
use codewiki::interface::cli::main::cli;
use codewiki::py::exceptions::format_exc;
use codewiki::py::path;
use codewiki::{interrupt, rt};

/// 1. rt::init_main_thread()  2. what importing the package does that a user can see, in import order:
/// load_dotenv() (codewiki/src/config.py:10) through the dotenv facade  3. interrupt::start_watcher()
/// 4. std::process::exit(cli().main(args, prog_name)): the `cli()` group of src/interface/cli/main.rs, the
/// arguments after argv[0], prog_name = the file name of argv[0].
fn main() {
    rt::init_main_thread();

    // `load_dotenv()` at import of codewiki/src/config.py, before the command line is read (also for
    // `--help`). An error there stops the import: Python prints a traceback and exits 1.
    if let Err(e) = dotenv::load_dotenv() {
        click::echo_err(&format_exc(&e));
        std::process::exit(1);
    }

    interrupt::start_watcher();

    // sys.argv: each argument decoded as Python does (os.fsdecode, surrogateescape for bad bytes).
    let mut argv = std::env::args_os().map(|a| path::to_text(Path::new(&a)));
    let argv0 = argv.next().unwrap_or_default();
    let args: Vec<String> = argv.collect();
    // click: `os.path.basename(sys.argv[0])`.
    let prog_name = path::basename(&argv0);

    std::process::exit(cli().main(&args, &prog_name));
}
