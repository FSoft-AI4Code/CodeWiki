//! The facade of click 8.2.1: commands, console output, test runner.
mod commands;
mod exceptions;
mod formatting;
mod params;
mod parser;
mod shell_completion;
mod streams;
mod termui;
pub mod testing;
mod types;

pub use self::commands::{Callback, Command, Context, Group};
pub use self::exceptions::ClickError;
pub use self::params::{Arg, Opt, Param, Params};
pub use self::shell_completion::shell_complete;
pub use self::streams::{
    is_tty, stream_flush, stream_write, streams_handle, terminal_columns, wrap_stream, RawStream,
    Stream, StreamFilter, StreamsGuard, StreamsHandle,
};
pub use self::termui::{
    confirm, echo, echo_err, echo_nl, echo_no_nl, secho, secho_err, style, unstyle, Color,
    ProgressBar, Style,
};
pub use self::types::{ParamType, Value};
