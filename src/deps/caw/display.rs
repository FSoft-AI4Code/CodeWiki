//! `caw/display.py`: what caw prints on stdout while an agent runs.
//!
//! Python prints through `rich` (14.1): a `Console` on stdout, `Text` objects for the lines and a `Panel` for
//! the result box. This file does the part of rich that reaches the output: the wrap at the console's width
//! (`rich/_wrap.py`, `Text.wrap`), cell widths (`rich/cells.py`), `Text.from_ansi` for tool output, console
//! markup and emoji codes inside the box, and the ANSI styles on a terminal.
//!
//! Stated limits (best effort, the text is the contract): on a terminal, colours that come from a tool's
//! own ANSI codes are written as the tool gave them (rich would lower them to the terminal's colour
//! system), hyperlinks of tool output are not written, and markup styles inside the result box are not
//! coloured; the `@` handlers of markup are not evaluated; cell widths follow the Unicode 15.0 table.

mod emoji;

use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use crate::deps::caw::{CawError, TextBlock, ThinkingBlock, ToolUse, UsageStats};
use crate::deps::click;
use crate::py::exceptions::{AnyError, PyException};
use crate::py::patch::{Patch, PatchGuard};

pub const LOG_ENV_VAR: &str = "CAW_LOG";

/// `caw.display.DisplayMode`: print modes for agent output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode {
    Full,
    Short,
    Result,
    Off,
}

impl DisplayMode {
    /// `DisplayMode(word)`: the value itself, exact.
    pub fn parse(word: &str) -> Result<DisplayMode, CawError> {
        match word {
            "full" => Ok(DisplayMode::Full),
            "short" => Ok(DisplayMode::Short),
            "result" => Ok(DisplayMode::Result),
            "off" => Ok(DisplayMode::Off),
            other => Err(CawError::Value(format!(
                "{} is not a valid DisplayMode",
                crate::py::fmt::repr_str(other)
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DisplayMode::Full => "full",
            DisplayMode::Short => "short",
            DisplayMode::Result => "result",
            DisplayMode::Off => "off",
        }
    }
}

/// `_truncate(text, max_len)`: newlines become spaces, the text is stripped, and a text over `max_len` code
/// points is its first `max_len - 1` and `…`.
pub fn truncate(text: &str, max_len: usize) -> String {
    let flat = text.replace('\n', " ");
    let stripped = crate::py::text::strip(&flat);
    if stripped.chars().count() <= max_len {
        return stripped.to_string();
    }
    // `text[: max_len - 1]`: a slice end of -1 (max_len 0) drops the last code point.
    let keep = match max_len.checked_sub(1) {
        Some(n) => n,
        None => stripped.chars().count().saturating_sub(1),
    };
    let mut out: String = stripped.chars().take(keep).collect();
    out.push('…');
    out
}

/// `_first_n_lines(text, n)`: the text itself when it has at most `n` lines, else the first `n` lines and
/// `… (<k> more lines)`.
pub fn first_n_lines(text: &str, n: usize) -> String {
    let lines = crate::py::text::splitlines(text, false);
    if lines.len() <= n {
        return text.to_string();
    }
    format!(
        "{}\n… ({} more lines)",
        lines[..n].join("\n"),
        lines.len() - n
    )
}

// ---------------------------------------------------------------------------------------------------
// Cell widths (rich/cells.py)

/// Ranges of code points that are not one cell wide: (first, last, cells). C0 and C1 control characters are
/// 0 cells too (`cell_width`).
#[rustfmt::skip]
static CELL_WIDTHS: &[(u32, u32, u8)] = &[
    (0x300, 0x36F, 0), (0x483, 0x489, 0), (0x591, 0x5BD, 0), (0x5BF, 0x5BF, 0), (0x5C1, 0x5C2, 0),
    (0x5C4, 0x5C5, 0), (0x5C7, 0x5C7, 0), (0x610, 0x61A, 0), (0x61C, 0x61C, 0), (0x64B, 0x65F, 0),
    (0x670, 0x670, 0), (0x6D6, 0x6DC, 0), (0x6DF, 0x6E4, 0), (0x6E7, 0x6E8, 0), (0x6EA, 0x6ED, 0),
    (0x711, 0x711, 0), (0x730, 0x74A, 0), (0x7A6, 0x7B0, 0), (0x7EB, 0x7F3, 0), (0x7FD, 0x7FD, 0),
    (0x816, 0x819, 0), (0x81B, 0x823, 0), (0x825, 0x827, 0), (0x829, 0x82D, 0), (0x859, 0x85B, 0),
    (0x898, 0x89F, 0), (0x8CA, 0x8E1, 0), (0x8E3, 0x903, 0), (0x93A, 0x93C, 0), (0x93E, 0x94F, 0),
    (0x951, 0x957, 0), (0x962, 0x963, 0), (0x981, 0x983, 0), (0x9BC, 0x9BC, 0), (0x9BE, 0x9C4, 0),
    (0x9C7, 0x9C8, 0), (0x9CB, 0x9CD, 0), (0x9D7, 0x9D7, 0), (0x9E2, 0x9E3, 0), (0x9FE, 0x9FE, 0),
    (0xA01, 0xA03, 0), (0xA3C, 0xA3C, 0), (0xA3E, 0xA42, 0), (0xA47, 0xA48, 0), (0xA4B, 0xA4D, 0),
    (0xA51, 0xA51, 0), (0xA70, 0xA71, 0), (0xA75, 0xA75, 0), (0xA81, 0xA83, 0), (0xABC, 0xABC, 0),
    (0xABE, 0xAC5, 0), (0xAC7, 0xAC9, 0), (0xACB, 0xACD, 0), (0xAE2, 0xAE3, 0), (0xAFA, 0xAFF, 0),
    (0xB01, 0xB03, 0), (0xB3C, 0xB3C, 0), (0xB3E, 0xB44, 0), (0xB47, 0xB48, 0), (0xB4B, 0xB4D, 0),
    (0xB55, 0xB57, 0), (0xB62, 0xB63, 0), (0xB82, 0xB82, 0), (0xBBE, 0xBC2, 0), (0xBC6, 0xBC8, 0),
    (0xBCA, 0xBCD, 0), (0xBD7, 0xBD7, 0), (0xC00, 0xC04, 0), (0xC3C, 0xC3C, 0), (0xC3E, 0xC44, 0),
    (0xC46, 0xC48, 0), (0xC4A, 0xC4D, 0), (0xC55, 0xC56, 0), (0xC62, 0xC63, 0), (0xC81, 0xC83, 0),
    (0xCBC, 0xCBC, 0), (0xCBE, 0xCC4, 0), (0xCC6, 0xCC8, 0), (0xCCA, 0xCCD, 0), (0xCD5, 0xCD6, 0),
    (0xCE2, 0xCE3, 0), (0xCF3, 0xCF3, 0), (0xD00, 0xD03, 0), (0xD3B, 0xD3C, 0), (0xD3E, 0xD44, 0),
    (0xD46, 0xD48, 0), (0xD4A, 0xD4D, 0), (0xD57, 0xD57, 0), (0xD62, 0xD63, 0), (0xD81, 0xD83, 0),
    (0xDCA, 0xDCA, 0), (0xDCF, 0xDD4, 0), (0xDD6, 0xDD6, 0), (0xDD8, 0xDDF, 0), (0xDF2, 0xDF3, 0),
    (0xE31, 0xE31, 0), (0xE34, 0xE3A, 0), (0xE47, 0xE4E, 0), (0xEB1, 0xEB1, 0), (0xEB4, 0xEBC, 0),
    (0xEC8, 0xECE, 0), (0xF18, 0xF19, 0), (0xF35, 0xF35, 0), (0xF37, 0xF37, 0), (0xF39, 0xF39, 0),
    (0xF3E, 0xF3F, 0), (0xF71, 0xF84, 0), (0xF86, 0xF87, 0), (0xF8D, 0xF97, 0), (0xF99, 0xFBC, 0),
    (0xFC6, 0xFC6, 0), (0x102B, 0x103E, 0), (0x1056, 0x1059, 0), (0x105E, 0x1060, 0), (0x1062, 0x1064, 0),
    (0x1067, 0x106D, 0), (0x1071, 0x1074, 0), (0x1082, 0x108D, 0), (0x108F, 0x108F, 0), (0x109A, 0x109D, 0),
    (0x1100, 0x115F, 2), (0x1160, 0x11FF, 0), (0x135D, 0x135F, 0), (0x1712, 0x1715, 0), (0x1732, 0x1734, 0),
    (0x1752, 0x1753, 0), (0x1772, 0x1773, 0), (0x17B4, 0x17D3, 0), (0x17DD, 0x17DD, 0), (0x180B, 0x180F, 0),
    (0x1885, 0x1886, 0), (0x18A9, 0x18A9, 0), (0x1920, 0x192B, 0), (0x1930, 0x193B, 0), (0x1A17, 0x1A1B, 0),
    (0x1A55, 0x1A5E, 0), (0x1A60, 0x1A7C, 0), (0x1A7F, 0x1A7F, 0), (0x1AB0, 0x1ACE, 0), (0x1B00, 0x1B04, 0),
    (0x1B34, 0x1B44, 0), (0x1B6B, 0x1B73, 0), (0x1B80, 0x1B82, 0), (0x1BA1, 0x1BAD, 0), (0x1BE6, 0x1BF3, 0),
    (0x1C24, 0x1C37, 0), (0x1CD0, 0x1CD2, 0), (0x1CD4, 0x1CE8, 0), (0x1CED, 0x1CED, 0), (0x1CF4, 0x1CF4, 0),
    (0x1CF7, 0x1CF9, 0), (0x1DC0, 0x1DFF, 0), (0x200B, 0x200F, 0), (0x2028, 0x202E, 0), (0x2060, 0x206F, 0),
    (0x20D0, 0x20F0, 0), (0x231A, 0x231B, 2), (0x2329, 0x232A, 2), (0x23E9, 0x23EC, 2), (0x23F0, 0x23F0, 2),
    (0x23F3, 0x23F3, 2), (0x25FD, 0x25FE, 2), (0x2614, 0x2615, 2), (0x2648, 0x2653, 2), (0x267F, 0x267F, 2),
    (0x2693, 0x2693, 2), (0x26A1, 0x26A1, 2), (0x26AA, 0x26AB, 2), (0x26BD, 0x26BE, 2), (0x26C4, 0x26C5, 2),
    (0x26CE, 0x26CE, 2), (0x26D4, 0x26D4, 2), (0x26EA, 0x26EA, 2), (0x26F2, 0x26F3, 2), (0x26F5, 0x26F5, 2),
    (0x26FA, 0x26FA, 2), (0x26FD, 0x26FD, 2), (0x2705, 0x2705, 2), (0x270A, 0x270B, 2), (0x2728, 0x2728, 2),
    (0x274C, 0x274C, 2), (0x274E, 0x274E, 2), (0x2753, 0x2755, 2), (0x2757, 0x2757, 2), (0x2795, 0x2797, 2),
    (0x27B0, 0x27B0, 2), (0x27BF, 0x27BF, 2), (0x2B1B, 0x2B1C, 2), (0x2B50, 0x2B50, 2), (0x2B55, 0x2B55, 2),
    (0x2CEF, 0x2CF1, 0), (0x2D7F, 0x2D7F, 0), (0x2DE0, 0x2DFF, 0), (0x2E80, 0x2E99, 2), (0x2E9B, 0x2EF3, 2),
    (0x2F00, 0x2FD5, 2), (0x2FF0, 0x2FFB, 2), (0x3000, 0x3029, 2), (0x302A, 0x302F, 0), (0x3030, 0x303E, 2),
    (0x3041, 0x3096, 2), (0x3099, 0x309A, 0), (0x309B, 0x30FF, 2), (0x3105, 0x312F, 2), (0x3131, 0x3163, 2),
    (0x3164, 0x3164, 0), (0x3165, 0x318E, 2), (0x3190, 0x31E3, 2), (0x31F0, 0x321E, 2), (0x3220, 0x3247, 2),
    (0x3250, 0x4DBF, 2), (0x4E00, 0xA48C, 2), (0xA490, 0xA4C6, 2), (0xA66F, 0xA672, 0), (0xA674, 0xA67D, 0),
    (0xA69E, 0xA69F, 0), (0xA6F0, 0xA6F1, 0), (0xA802, 0xA802, 0), (0xA806, 0xA806, 0), (0xA80B, 0xA80B, 0),
    (0xA823, 0xA827, 0), (0xA82C, 0xA82C, 0), (0xA880, 0xA881, 0), (0xA8B4, 0xA8C5, 0), (0xA8E0, 0xA8F1, 0),
    (0xA8FF, 0xA8FF, 0), (0xA926, 0xA92D, 0), (0xA947, 0xA953, 0), (0xA960, 0xA97C, 2), (0xA980, 0xA983, 0),
    (0xA9B3, 0xA9C0, 0), (0xA9E5, 0xA9E5, 0), (0xAA29, 0xAA36, 0), (0xAA43, 0xAA43, 0), (0xAA4C, 0xAA4D, 0),
    (0xAA7B, 0xAA7D, 0), (0xAAB0, 0xAAB0, 0), (0xAAB2, 0xAAB4, 0), (0xAAB7, 0xAAB8, 0), (0xAABE, 0xAABF, 0),
    (0xAAC1, 0xAAC1, 0), (0xAAEB, 0xAAEF, 0), (0xAAF5, 0xAAF6, 0), (0xABE3, 0xABEA, 0), (0xABEC, 0xABED, 0),
    (0xAC00, 0xD7A3, 2), (0xD7B0, 0xD7FF, 0), (0xF900, 0xFAFF, 2), (0xFB1E, 0xFB1E, 0), (0xFE00, 0xFE0F, 0),
    (0xFE10, 0xFE19, 2), (0xFE20, 0xFE2F, 0), (0xFE30, 0xFE52, 2), (0xFE54, 0xFE66, 2), (0xFE68, 0xFE6B, 2),
    (0xFEFF, 0xFEFF, 0), (0xFF01, 0xFF60, 2), (0xFFA0, 0xFFA0, 0), (0xFFE0, 0xFFE6, 2), (0xFFF0, 0xFFFB, 0),
    (0x101FD, 0x101FD, 0), (0x102E0, 0x102E0, 0), (0x10376, 0x1037A, 0), (0x10A01, 0x10A03, 0),
    (0x10A05, 0x10A06, 0), (0x10A0C, 0x10A0F, 0), (0x10A38, 0x10A3A, 0), (0x10A3F, 0x10A3F, 0),
    (0x10AE5, 0x10AE6, 0), (0x10D24, 0x10D27, 0), (0x10EAB, 0x10EAC, 0), (0x10EFD, 0x10EFF, 0),
    (0x10F46, 0x10F50, 0), (0x10F82, 0x10F85, 0), (0x11000, 0x11002, 0), (0x11038, 0x11046, 0),
    (0x11070, 0x11070, 0), (0x11073, 0x11074, 0), (0x1107F, 0x11082, 0), (0x110B0, 0x110BA, 0),
    (0x110C2, 0x110C2, 0), (0x11100, 0x11102, 0), (0x11127, 0x11134, 0), (0x11145, 0x11146, 0),
    (0x11173, 0x11173, 0), (0x11180, 0x11182, 0), (0x111B3, 0x111C0, 0), (0x111C9, 0x111CC, 0),
    (0x111CE, 0x111CF, 0), (0x1122C, 0x11237, 0), (0x1123E, 0x1123E, 0), (0x11241, 0x11241, 0),
    (0x112DF, 0x112EA, 0), (0x11300, 0x11303, 0), (0x1133B, 0x1133C, 0), (0x1133E, 0x11344, 0),
    (0x11347, 0x11348, 0), (0x1134B, 0x1134D, 0), (0x11357, 0x11357, 0), (0x11362, 0x11363, 0),
    (0x11366, 0x1136C, 0), (0x11370, 0x11374, 0), (0x11435, 0x11446, 0), (0x1145E, 0x1145E, 0),
    (0x114B0, 0x114C3, 0), (0x115AF, 0x115B5, 0), (0x115B8, 0x115C0, 0), (0x115DC, 0x115DD, 0),
    (0x11630, 0x11640, 0), (0x116AB, 0x116B7, 0), (0x1171D, 0x1172B, 0), (0x1182C, 0x1183A, 0),
    (0x11930, 0x11935, 0), (0x11937, 0x11938, 0), (0x1193B, 0x1193E, 0), (0x11940, 0x11940, 0),
    (0x11942, 0x11943, 0), (0x119D1, 0x119D7, 0), (0x119DA, 0x119E0, 0), (0x119E4, 0x119E4, 0),
    (0x11A01, 0x11A0A, 0), (0x11A33, 0x11A39, 0), (0x11A3B, 0x11A3E, 0), (0x11A47, 0x11A47, 0),
    (0x11A51, 0x11A5B, 0), (0x11A8A, 0x11A99, 0), (0x11C2F, 0x11C36, 0), (0x11C38, 0x11C3F, 0),
    (0x11C92, 0x11CA7, 0), (0x11CA9, 0x11CB6, 0), (0x11D31, 0x11D36, 0), (0x11D3A, 0x11D3A, 0),
    (0x11D3C, 0x11D3D, 0), (0x11D3F, 0x11D45, 0), (0x11D47, 0x11D47, 0), (0x11D8A, 0x11D8E, 0),
    (0x11D90, 0x11D91, 0), (0x11D93, 0x11D97, 0), (0x11EF3, 0x11EF6, 0), (0x11F00, 0x11F01, 0),
    (0x11F03, 0x11F03, 0), (0x11F34, 0x11F3A, 0), (0x11F3E, 0x11F42, 0), (0x13430, 0x13440, 0),
    (0x13447, 0x13455, 0), (0x16AF0, 0x16AF4, 0), (0x16B30, 0x16B36, 0), (0x16F4F, 0x16F4F, 0),
    (0x16F51, 0x16F87, 0), (0x16F8F, 0x16F92, 0), (0x16FE0, 0x16FE3, 2), (0x16FE4, 0x16FE4, 0),
    (0x16FF0, 0x16FF1, 0), (0x17000, 0x187F7, 2), (0x18800, 0x18CD5, 2), (0x18D00, 0x18D08, 2),
    (0x1AFF0, 0x1AFF3, 2), (0x1AFF5, 0x1AFFB, 2), (0x1AFFD, 0x1AFFE, 2), (0x1B000, 0x1B122, 2),
    (0x1B132, 0x1B132, 2), (0x1B150, 0x1B152, 2), (0x1B155, 0x1B155, 2), (0x1B164, 0x1B167, 2),
    (0x1B170, 0x1B2FB, 2), (0x1BC9D, 0x1BC9E, 0), (0x1BCA0, 0x1BCA3, 0), (0x1CF00, 0x1CF2D, 0),
    (0x1CF30, 0x1CF46, 0), (0x1D165, 0x1D169, 0), (0x1D16D, 0x1D182, 0), (0x1D185, 0x1D18B, 0),
    (0x1D1AA, 0x1D1AD, 0), (0x1D242, 0x1D244, 0), (0x1DA00, 0x1DA36, 0), (0x1DA3B, 0x1DA6C, 0),
    (0x1DA75, 0x1DA75, 0), (0x1DA84, 0x1DA84, 0), (0x1DA9B, 0x1DA9F, 0), (0x1DAA1, 0x1DAAF, 0),
    (0x1E000, 0x1E006, 0), (0x1E008, 0x1E018, 0), (0x1E01B, 0x1E021, 0), (0x1E023, 0x1E024, 0),
    (0x1E026, 0x1E02A, 0), (0x1E08F, 0x1E08F, 0), (0x1E130, 0x1E136, 0), (0x1E2AE, 0x1E2AE, 0),
    (0x1E2EC, 0x1E2EF, 0), (0x1E4EC, 0x1E4EF, 0), (0x1E8D0, 0x1E8D6, 0), (0x1E944, 0x1E94A, 0),
    (0x1F004, 0x1F004, 2), (0x1F0CF, 0x1F0CF, 2), (0x1F18E, 0x1F18E, 2), (0x1F191, 0x1F19A, 2),
    (0x1F200, 0x1F202, 2), (0x1F210, 0x1F23B, 2), (0x1F240, 0x1F248, 2), (0x1F250, 0x1F251, 2),
    (0x1F260, 0x1F265, 2), (0x1F300, 0x1F320, 2), (0x1F32D, 0x1F335, 2), (0x1F337, 0x1F37C, 2),
    (0x1F37E, 0x1F393, 2), (0x1F3A0, 0x1F3CA, 2), (0x1F3CF, 0x1F3D3, 2), (0x1F3E0, 0x1F3F0, 2),
    (0x1F3F4, 0x1F3F4, 2), (0x1F3F8, 0x1F3FA, 2), (0x1F3FB, 0x1F3FF, 0), (0x1F400, 0x1F43E, 2),
    (0x1F440, 0x1F440, 2), (0x1F442, 0x1F4FC, 2), (0x1F4FF, 0x1F53D, 2), (0x1F54B, 0x1F54E, 2),
    (0x1F550, 0x1F567, 2), (0x1F57A, 0x1F57A, 2), (0x1F595, 0x1F596, 2), (0x1F5A4, 0x1F5A4, 2),
    (0x1F5FB, 0x1F64F, 2), (0x1F680, 0x1F6C5, 2), (0x1F6CC, 0x1F6CC, 2), (0x1F6D0, 0x1F6D2, 2),
    (0x1F6D5, 0x1F6D7, 2), (0x1F6DC, 0x1F6DF, 2), (0x1F6EB, 0x1F6EC, 2), (0x1F6F4, 0x1F6FC, 2),
    (0x1F7E0, 0x1F7EB, 2), (0x1F7F0, 0x1F7F0, 2), (0x1F90C, 0x1F93A, 2), (0x1F93C, 0x1F945, 2),
    (0x1F947, 0x1F9FF, 2), (0x1FA70, 0x1FA7C, 2), (0x1FA80, 0x1FA88, 2), (0x1FA90, 0x1FABD, 2),
    (0x1FABF, 0x1FAC5, 2), (0x1FACE, 0x1FADB, 2), (0x1FAE0, 0x1FAE8, 2), (0x1FAF0, 0x1FAF8, 2),
    (0x20000, 0x2FFFD, 2), (0x30000, 0x3FFFD, 2), (0xE0000, 0xE0FFF, 0),
];

/// Ranges rich takes as one cell wide without a look-up (`_SINGLE_CELL_UNICODE_RANGES`).
fn is_single_cell_char(c: char) -> bool {
    matches!(u32::from(c), 0x20..=0x7E | 0xA0..=0xAC | 0xAE..=0x2FF | 0x370..=0x482 | 0x2500..=0x25FC | 0x2800..=0x28FF)
}

/// `get_character_cell_size`: 0, 1 or 2.
fn cell_width(c: char) -> usize {
    let code = u32::from(c);
    if (code != 0 && code < 32) || (0x7F..0xA0).contains(&code) {
        return 0;
    }
    match CELL_WIDTHS.binary_search_by(|&(start, end, _)| {
        if code < start {
            std::cmp::Ordering::Greater
        } else if code > end {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        Ok(index) => usize::from(CELL_WIDTHS[index].2),
        Err(_) => 1,
    }
}

/// `cell_len`: the cells a text takes on a terminal.
fn cell_len(chars: &[char]) -> usize {
    chars.iter().map(|&c| cell_width(c)).sum()
}

/// `chop_cells` (rich 14.1): cut a text into pieces of at most `width` cells, character by character.
fn chop_cells(chars: &[char], width: usize) -> Vec<Vec<char>> {
    let mut lines: Vec<Vec<char>> = vec![Vec::new()];
    let mut total = 0usize;
    for &c in chars {
        let cells = cell_width(c);
        if total + cells > width {
            lines.push(vec![c]);
            total = cells;
        } else if let Some(last) = lines.last_mut() {
            last.push(c);
            total += cells;
        }
    }
    lines
}

/// `set_cell_size(text, total)` (rich 14.1) on a line that is wider than `total`: the first characters that
/// fill `total` cells; a wide character cut in half becomes one space (with that character's style).
fn crop_cells(line: &mut Vec<(char, Style)>, total: usize) {
    if line.iter().all(|&(c, _)| is_single_cell_char(c)) {
        line.truncate(total);
        return;
    }
    if total == 0 {
        line.clear();
        return;
    }
    let cells_before = |n: usize, line: &[(char, Style)]| -> usize {
        line[..n].iter().map(|&(c, _)| cell_width(c)).sum()
    };
    let (mut start, mut end) = (0usize, line.len());
    // rich's binary search; a step that changes nothing ends it (Python would loop for ever there).
    loop {
        let pos = (start + end) / 2;
        let take = (pos + 1).min(line.len());
        let before_len = cells_before(take, line);
        if before_len == total + 1 && take > 0 && cell_width(line[take - 1].0) == 2 {
            let style = line[take - 1].1;
            line.truncate(take - 1);
            line.push((' ', style));
            return;
        }
        if before_len == total {
            line.truncate(take);
            return;
        }
        let (new_start, new_end) = if before_len > total {
            (start, pos)
        } else {
            (pos, end)
        };
        if (new_start, new_end) == (start, end) {
            // No exact fit: keep what fits.
            let mut cells = 0usize;
            let keep = line
                .iter()
                .take_while(|&&(c, _)| {
                    cells += cell_width(c);
                    cells <= total
                })
                .count();
            line.truncate(keep);
            return;
        }
        start = new_start;
        end = new_end;
    }
}

// ---------------------------------------------------------------------------------------------------
// Styles (rich/style.py, the part that reaches the output)

/// A colour of a style, as rich writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Colour {
    #[default]
    None,
    /// `default`: 39 / 49
    Default,
    /// the 16 standard colours: 30-37 and 90-97 / 40-47 and 100-107
    Standard(u8),
    /// 256 colours: 38;5;n / 48;5;n
    EightBit(u8),
    /// 38;2;r;g;b / 48;2;r;g;b
    Rgb(u8, u8, u8),
}

impl Colour {
    /// `Color.from_ansi(n)`
    fn from_ansi(n: u8) -> Colour {
        if n < 16 {
            Colour::Standard(n)
        } else {
            Colour::EightBit(n)
        }
    }

    fn codes(self, foreground: bool) -> Option<String> {
        let (base, bright, extended) = if foreground {
            (30u16, 90u16, 38u16)
        } else {
            (40, 100, 48)
        };
        match self {
            Colour::None => None,
            Colour::Default => Some((base + 9).to_string()),
            Colour::Standard(n) if n < 8 => Some((base + u16::from(n)).to_string()),
            Colour::Standard(n) => Some((bright + u16::from(n) - 8).to_string()),
            Colour::EightBit(n) => Some(format!("{extended};5;{n}")),
            Colour::Rgb(r, g, b) => Some(format!("{extended};2;{r};{g};{b}")),
        }
    }
}

/// The attributes in rich's order, with their SGR codes.
const ATTRIBUTE_CODES: [&str; 13] = [
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "21", "51", "52", "53",
];
const BOLD: u16 = 1 << 0;
const DIM: u16 = 1 << 1;
const ITALIC: u16 = 1 << 2;
const UNDERLINE: u16 = 1 << 3;
const BLINK: u16 = 1 << 4;
const BLINK2: u16 = 1 << 5;
const REVERSE: u16 = 1 << 6;
const CONCEAL: u16 = 1 << 7;
const STRIKE: u16 = 1 << 8;
const UNDERLINE2: u16 = 1 << 9;
const FRAME: u16 = 1 << 10;
const ENCIRCLE: u16 = 1 << 11;
const OVERLINE: u16 = 1 << 12;

/// A rich `Style`: which attributes it sets (on or off) and its colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Style {
    set: u16,
    on: u16,
    fg: Colour,
    bg: Colour,
}

impl Style {
    const NULL: Style = Style {
        set: 0,
        on: 0,
        fg: Colour::None,
        bg: Colour::None,
    };

    const fn attrs(on: u16) -> Style {
        Style {
            set: on,
            on,
            fg: Colour::None,
            bg: Colour::None,
        }
    }

    const fn fg(on: u16, colour: u8) -> Style {
        Style {
            set: on,
            on,
            fg: Colour::Standard(colour),
            bg: Colour::None,
        }
    }

    const fn off(off: u16) -> Style {
        Style {
            set: off,
            on: 0,
            fg: Colour::None,
            bg: Colour::None,
        }
    }

    /// `self + other`: what `other` sets wins.
    fn add(self, other: Style) -> Style {
        Style {
            set: self.set | other.set,
            on: (self.on & !other.set) | (other.on & other.set),
            fg: if other.fg == Colour::None {
                self.fg
            } else {
                other.fg
            },
            bg: if other.bg == Colour::None {
                self.bg
            } else {
                other.bg
            },
        }
    }

    /// The SGR codes rich writes for the style (`_make_ansi_codes`); colours left out under NO_COLOR.
    fn codes(self, no_color: bool) -> String {
        let attributes = self.on & self.set;
        let mut codes: Vec<String> = ATTRIBUTE_CODES
            .iter()
            .enumerate()
            .filter(|(bit, _)| attributes & (1 << bit) != 0)
            .map(|(_, code)| (*code).to_string())
            .collect();
        if !no_color {
            codes.extend(self.fg.codes(true));
            codes.extend(self.bg.codes(false));
        }
        codes.join(";")
    }
}

const STYLE_DIM_BOLD: Style = Style::attrs(BOLD | DIM);
const STYLE_BOLD: Style = Style::attrs(BOLD);
const STYLE_DIM: Style = Style::attrs(DIM);
const STYLE_BOLD_BLUE: Style = Style::fg(BOLD, 4);
const STYLE_BOLD_GREEN: Style = Style::fg(BOLD, 2);
const STYLE_DIM_MAGENTA: Style = Style::fg(DIM, 5);
const STYLE_BOLD_YELLOW: Style = Style::fg(BOLD, 3);
const STYLE_BOLD_CYAN: Style = Style::fg(BOLD, 6);
const STYLE_BOLD_RED: Style = Style::fg(BOLD, 1);
const STYLE_GREEN: Style = Style::fg(0, 2);

/// A rich `Text`: each character with its style.
type Line = Vec<(char, Style)>;

/// `strip_control_codes`: bell, backspace, vertical tab, form feed and carriage return are dropped.
fn is_stripped_control(c: char) -> bool {
    matches!(c, '\x07' | '\x08' | '\x0b' | '\x0c' | '\r')
}

/// `Text.append(text, style)`
fn append(line: &mut Line, text: &str, style: Style) {
    line.extend(
        text.chars()
            .filter(|&c| !is_stripped_control(c))
            .map(|c| (c, style)),
    );
}

// ---------------------------------------------------------------------------------------------------
// The wrap (rich/_wrap.py and Text.wrap)

/// `re_word = \s*\S+\s*` matched one after the other: (start, end) of each word, in characters.
fn words(chars: &[char]) -> Vec<(usize, usize)> {
    let space = |c: char| crate::py::text::is_space(c);
    let mut out = Vec::new();
    let mut position = 0usize;
    loop {
        let mut index = position;
        while index < chars.len() && space(chars[index]) {
            index += 1;
        }
        if index == chars.len() {
            return out;
        }
        while index < chars.len() && !space(chars[index]) {
            index += 1;
        }
        while index < chars.len() && space(chars[index]) {
            index += 1;
        }
        out.push((position, index));
        position = index;
    }
}

/// `str.rstrip()` of a piece of characters.
fn rstripped(chars: &[char]) -> &[char] {
    let mut end = chars.len();
    while end > 0 && crate::py::text::is_space(chars[end - 1]) {
        end -= 1;
    }
    &chars[..end]
}

/// `divide_line(text, width, fold=True)`: the character offsets to break the line at.
fn divide_line(chars: &[char], width: usize) -> Vec<usize> {
    let mut breaks = Vec::new();
    let mut cell_offset: i64 = 0;
    let width_cells = i64::try_from(width).unwrap_or(i64::MAX);
    for (start, end) in words(chars) {
        let word = &chars[start..end];
        let word_length = i64::try_from(cell_len(rstripped(word))).unwrap_or(i64::MAX);
        let remaining_space = width_cells - cell_offset;
        if remaining_space >= word_length {
            cell_offset += i64::try_from(cell_len(word)).unwrap_or(i64::MAX);
        } else if word_length > width_cells {
            let folded = chop_cells(word, width);
            let mut start = start;
            let count = folded.len();
            for (index, piece) in folded.iter().enumerate() {
                if start != 0 {
                    breaks.push(start);
                }
                if index + 1 == count {
                    cell_offset = i64::try_from(cell_len(piece)).unwrap_or(i64::MAX);
                } else {
                    start += piece.len();
                }
            }
        } else if cell_offset != 0 && start != 0 {
            breaks.push(start);
            cell_offset = i64::try_from(cell_len(word)).unwrap_or(i64::MAX);
        }
    }
    breaks
}

/// `Text.expand_tabs(8)` of one line: a tab becomes a space and more spaces up to the next multiple of 8
/// cells, all with the tab's style.
fn expand_tabs(line: &[(char, Style)]) -> Line {
    let mut out = Line::with_capacity(line.len());
    let mut cell_position = 0usize;
    for &(c, style) in line {
        if c == '\t' {
            out.push((' ', style));
            cell_position += 1;
            let remainder = cell_position % 8;
            if remainder != 0 {
                let spaces = 8 - remainder;
                out.extend(std::iter::repeat((' ', style)).take(spaces));
                cell_position += spaces;
            }
        } else {
            out.push((c, style));
            cell_position += cell_width(c);
        }
    }
    out
}

/// `Text.wrap(console, width)` with rich's defaults (justify "default", overflow "fold", tabs of 8).
fn wrap_line(text: &[(char, Style)], width: usize) -> Vec<Line> {
    let mut lines = Vec::new();
    for source in text.split(|&(c, _)| c == '\n') {
        let line = if source.iter().any(|&(c, _)| c == '\t') {
            expand_tabs(source)
        } else {
            source.to_vec()
        };
        let plain: Vec<char> = line.iter().map(|&(c, _)| c).collect();
        let mut offsets = vec![0usize];
        offsets.extend(divide_line(&plain, width));
        offsets.push(line.len());
        for pair in offsets.windows(2) {
            let mut piece: Line = line[pair[0]..pair[1].max(pair[0])].to_vec();
            // rstrip_end(width): white space past the width, counted in characters.
            if piece.len() > width {
                let excess = piece.len() - width;
                let trailing = piece
                    .iter()
                    .rev()
                    .take_while(|&&(c, _)| crate::py::text::is_space(c))
                    .count();
                piece.truncate(piece.len() - trailing.min(excess));
            }
            // truncate(width, overflow="fold")
            if piece.iter().map(|&(c, _)| cell_width(c)).sum::<usize>() > width {
                crop_cells(&mut piece, width);
            }
            lines.push(piece);
        }
    }
    lines
}

/// rich's wrap of one printed text at `width` cells: the lines as they are printed (no line end).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut line = Line::new();
    append(&mut line, text, Style::NULL);
    wrap_line(&line, width)
        .iter()
        .map(|l| l.iter().map(|&(c, _)| c).collect())
        .collect()
}

// ---------------------------------------------------------------------------------------------------
// Text.from_ansi (rich/ansi.py)

/// One piece of `_ansi_tokenize`: plain text, an SGR parameter text, an OSC sequence (a hyperlink: not
/// written, see the stated limits) or another escape sequence.
enum AnsiToken {
    Plain(String),
    Sgr(String),
    Osc,
    Other,
}

/// The escape sequence that starts at `chars[i]` (an ESC), as `re_ansi` matches it: its end and its token.
fn match_escape(chars: &[char], i: usize) -> Option<(usize, AnsiToken)> {
    let next = *chars.get(i + 1)?;
    // (?:\x1b[0-?])
    if ('0'..='?').contains(&next) {
        return Some((i + 2, AnsiToken::Other));
    }
    // (?:\x1b\](.*?)\x1b\\)
    if next == ']' {
        let mut j = i + 2;
        while j + 1 < chars.len() && chars[j] != '\n' {
            if chars[j] == '\x1b' && chars[j + 1] == '\\' {
                return Some((j + 2, AnsiToken::Osc));
            }
            j += 1;
        }
    }
    // (?:\x1b([(@-Z\\-_]|\[[0-?]*[ -/]*[@-~]))
    if next == '(' || ('@'..='Z').contains(&next) || ('\\'..='_').contains(&next) {
        return Some((i + 2, AnsiToken::Sgr(next.to_string())));
    }
    if next == '[' {
        let mut j = i + 2;
        while j < chars.len() && ('0'..='?').contains(&chars[j]) {
            j += 1;
        }
        while j < chars.len() && (' '..='/').contains(&chars[j]) {
            j += 1;
        }
        if j < chars.len() && ('@'..='~').contains(&chars[j]) {
            let sgr: String = chars[i + 1..=j].iter().collect();
            return Some((j + 1, AnsiToken::Sgr(sgr)));
        }
    }
    None
}

/// `_ansi_tokenize`
fn ansi_tokenize(text: &str) -> Vec<AnsiToken> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut position = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '\x1b' {
            i += 1;
            continue;
        }
        let Some((end, token)) = match_escape(&chars, i) else {
            i += 1;
            continue;
        };
        if i > position {
            tokens.push(AnsiToken::Plain(chars[position..i].iter().collect()));
        }
        match token {
            AnsiToken::Sgr(sgr) => {
                if sgr == "(" {
                    position = end + 1;
                    i = end;
                    continue;
                }
                if let Some(params) = sgr.strip_suffix('m') {
                    tokens.push(AnsiToken::Sgr(params.chars().skip(1).collect()));
                }
            }
            other => tokens.push(other),
        }
        position = end;
        i = end;
    }
    if position < chars.len() {
        tokens.push(AnsiToken::Plain(chars[position..].iter().collect()));
    }
    tokens
}

/// `SGR_STYLE_MAP[code]` as a style to add.
fn sgr_style(code: u8) -> Option<Style> {
    let colour = |fg: Colour, bg: Colour| Style {
        fg,
        bg,
        ..Style::NULL
    };
    Some(match code {
        1 => Style::attrs(BOLD),
        2 => Style::attrs(DIM),
        3 => Style::attrs(ITALIC),
        4 => Style::attrs(UNDERLINE),
        5 => Style::attrs(BLINK),
        6 => Style::attrs(BLINK2),
        7 => Style::attrs(REVERSE),
        8 => Style::attrs(CONCEAL),
        9 => Style::attrs(STRIKE),
        21 => Style::attrs(UNDERLINE2),
        22 => Style::off(DIM | BOLD),
        23 => Style::off(ITALIC),
        24 => Style::off(UNDERLINE),
        25 => Style::off(BLINK),
        26 => Style::off(BLINK2),
        27 => Style::off(REVERSE),
        28 => Style::off(CONCEAL),
        29 => Style::off(STRIKE),
        30..=37 => colour(Colour::Standard(code - 30), Colour::None),
        39 => colour(Colour::Default, Colour::None),
        40..=47 => colour(Colour::None, Colour::Standard(code - 40)),
        49 => colour(Colour::None, Colour::Default),
        51 => Style::attrs(FRAME),
        52 => Style::attrs(ENCIRCLE),
        53 => Style::attrs(OVERLINE),
        54 => Style::off(FRAME | ENCIRCLE),
        55 => Style::off(OVERLINE),
        90..=97 => colour(Colour::Standard(code - 90 + 8), Colour::None),
        100..=107 => colour(Colour::None, Colour::Standard(code - 100 + 8)),
        _ => return None,
    })
}

/// The SGR parameters of one sequence applied to the decoder's style.
fn apply_sgr(style: Style, params: &str) -> Style {
    let codes: Vec<u8> = params
        .split(';')
        .filter(|code| code.is_empty() || code.chars().all(|c| c.is_ascii_digit()))
        .map(|code| {
            let value = code.bytes().fold(0u32, |acc, b| {
                acc.saturating_mul(10).saturating_add(u32::from(b - b'0'))
            });
            u8::try_from(value.min(255)).unwrap_or(255)
        })
        .collect();
    let mut style = style;
    let mut iter = codes.into_iter();
    while let Some(code) = iter.next() {
        match code {
            0 => style = Style::NULL,
            38 | 48 => {
                let foreground = code == 38;
                let picked = match iter.next() {
                    Some(5) => iter.next().map(Colour::from_ansi),
                    Some(2) => match (iter.next(), iter.next(), iter.next()) {
                        (Some(r), Some(g), Some(b)) => Some(Colour::Rgb(r, g, b)),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(colour) = picked {
                    let added = if foreground {
                        Style {
                            fg: colour,
                            ..Style::NULL
                        }
                    } else {
                        Style {
                            bg: colour,
                            ..Style::NULL
                        }
                    };
                    style = style.add(added);
                }
            }
            other => {
                if let Some(added) = sgr_style(other) {
                    style = style.add(added);
                }
            }
        }
    }
    style
}

/// `Text.from_ansi(text, style=base)` (rich 14.1): the lines of `splitlines()`, each from its last `\r` on,
/// escape sequences taken out (SGR codes kept as styles over `base`), joined by `\n`.
fn from_ansi(text: &str, base: Style) -> Line {
    let mut out = Line::new();
    let mut decoder = Style::NULL;
    for (index, line) in crate::py::text::splitlines(text, false)
        .into_iter()
        .enumerate()
    {
        if index > 0 {
            out.push(('\n', base));
        }
        let line = line.rsplit('\r').next().unwrap_or(line);
        for token in ansi_tokenize(line) {
            match token {
                AnsiToken::Plain(plain) => append(&mut out, &plain, base.add(decoder)),
                AnsiToken::Sgr(params) => decoder = apply_sgr(decoder, &params),
                AnsiToken::Osc | AnsiToken::Other => {}
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------
// Console markup and emoji codes (rich/markup.py, rich/_emoji_replace.py): the text of the result box

/// `rich.errors.MarkupError`: a closing tag that closes nothing. It leaves `on_turn_end` as in Python.
#[derive(Debug)]
struct MarkupError(String);

impl std::fmt::Display for MarkupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MarkupError {}

impl PyException for MarkupError {
    fn class_name(&self) -> &str {
        "MarkupError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// `_emoji_replace(text)`: each `:name:` / `:name-emoji:` / `:name-text:` (no white space inside) whose
/// name, in lower case, is an emoji code becomes the emoji (and the variation selector); others stay.
fn emoji_replace(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let space = |c: char| crate::py::text::is_space(c);
    let starts_with = |at: usize, word: &str| {
        let word: Vec<char> = word.chars().collect();
        chars.len() >= at + word.len() && chars[at..at + word.len()] == word[..]
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != ':' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // The shortest name after which the rest of the pattern matches.
        let mut found: Option<(usize, usize, &str)> = None; // (name end, match end, variant)
        let mut q = i + 1;
        while q < chars.len() {
            if starts_with(q, "-emoji:") {
                found = Some((q, q + 7, "\u{fe0f}"));
                break;
            }
            if starts_with(q, "-text:") {
                found = Some((q, q + 6, "\u{fe0e}"));
                break;
            }
            if chars[q] == ':' {
                found = Some((q, q + 1, ""));
                break;
            }
            if space(chars[q]) {
                break;
            }
            q += 1;
        }
        match found {
            Some((name_end, end, variant)) => {
                let name: String = chars[i + 1..name_end]
                    .iter()
                    .collect::<String>()
                    .to_lowercase();
                match emoji::lookup(&name) {
                    Some(emoji) => {
                        out.push_str(emoji);
                        out.push_str(variant);
                    }
                    None => out.extend(&chars[i..end]),
                }
                i = end;
            }
            None => {
                out.push(':');
                i += 1;
            }
        }
    }
    out
}

/// The attribute of a style word (`STYLE_ATTRIBUTES`): its bit.
fn attribute_bit(word: &str) -> Option<u16> {
    Some(match word {
        "bold" | "b" => BOLD,
        "dim" | "d" => DIM,
        "italic" | "i" => ITALIC,
        "underline" | "u" => UNDERLINE,
        "blink" => BLINK,
        "blink2" => BLINK2,
        "reverse" | "r" => REVERSE,
        "conceal" | "c" => CONCEAL,
        "strike" | "s" => STRIKE,
        "underline2" | "uu" => UNDERLINE2,
        "frame" => FRAME,
        "encircle" => ENCIRCLE,
        "overline" | "o" => OVERLINE,
        _ => return None,
    })
}

/// `Style.normalize(name)`: `str(Style.parse(name))` (attributes in rich's order, then the colour, `on` the
/// background, `link` the address), or the name stripped and in lower case when it does not parse. Colour
/// names are not checked against rich's table (a stated limit): any other word is taken as a colour.
fn normalize_style(name: &str) -> String {
    let fallback = || crate::py::text::strip(name).to_lowercase();
    if name.is_empty() || crate::py::text::strip(name) == "none" {
        return "none".to_string();
    }
    let (mut set, mut on) = (0u16, 0u16);
    let (mut colour, mut background, mut link): (Option<String>, Option<String>, Option<String>) =
        (None, None, None);
    let mut words = crate::py::text::split_whitespace(name).into_iter();
    while let Some(original) = words.next() {
        let word = original.to_lowercase();
        match word.as_str() {
            "on" => match words.next() {
                Some(next) => background = Some(next.to_string()),
                None => return fallback(),
            },
            "not" => match words.next().and_then(attribute_bit) {
                Some(bit) => {
                    set |= bit;
                    on &= !bit;
                }
                None => return fallback(),
            },
            "link" => match words.next() {
                Some(next) => link = Some(next.to_string()),
                None => return fallback(),
            },
            other => match attribute_bit(other) {
                Some(bit) => {
                    set |= bit;
                    on |= bit;
                }
                None => colour = Some(word.clone()),
            },
        }
    }
    const NAMES: [&str; 13] = [
        "bold",
        "dim",
        "italic",
        "underline",
        "blink",
        "blink2",
        "reverse",
        "conceal",
        "strike",
        "underline2",
        "frame",
        "encircle",
        "overline",
    ];
    let mut parts: Vec<String> = Vec::new();
    for (bit, attribute) in NAMES.iter().enumerate() {
        if set & (1 << bit) != 0 {
            parts.push(if on & (1 << bit) != 0 {
                (*attribute).to_string()
            } else {
                format!("not {attribute}")
            });
        }
    }
    parts.extend(colour);
    if let Some(background) = background {
        parts.push("on".to_string());
        parts.push(background);
    }
    if let Some(link) = link {
        parts.push("link".to_string());
        parts.push(link);
    }
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join(" ")
    }
}

/// One tag of `RE_TAGS = ((\\*)\[([a-z#/@][^[]*?)])` found at `chars[i]`: (end, backslashes, tag text).
fn match_tag(chars: &[char], i: usize) -> Option<(usize, usize, String)> {
    let mut j = i;
    while j < chars.len() && chars[j] == '\\' {
        j += 1;
    }
    let backslashes = j - i;
    if chars.get(j) != Some(&'[') {
        return None;
    }
    let first = *chars.get(j + 1)?;
    if !(first.is_ascii_lowercase() || matches!(first, '#' | '/' | '@')) {
        return None;
    }
    let mut k = j + 2;
    while k < chars.len() {
        match chars[k] {
            ']' => return Some((k + 1, backslashes, chars[j + 1..k].iter().collect())),
            '[' => return None,
            _ => k += 1,
        }
    }
    None
}

/// `rich.markup.render(markup)`, the plain text of it: tags taken out, `\[` and escaped tags kept as text,
/// emoji codes replaced, control codes dropped. Err: a closing tag that closes nothing.
fn render_markup(markup: &str) -> Result<String, MarkupError> {
    let clean =
        |text: &str| -> String { text.chars().filter(|&c| !is_stripped_control(c)).collect() };
    if !markup.contains('[') {
        return Ok(clean(&emoji_replace(markup)));
    }
    let chars: Vec<char> = markup.chars().collect();
    let mut out = String::new();
    let mut stack: Vec<String> = Vec::new();
    let plain = |text: &str, out: &mut String| {
        out.push_str(&clean(&emoji_replace(&text.replace("\\[", "["))))
    };
    let mut position = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '\\' && chars[i] != '[' {
            i += 1;
            continue;
        }
        let Some((end, escapes, tag_text)) = match_tag(&chars, i) else {
            i += 1;
            continue;
        };
        let mut start = i;
        if start > position {
            plain(&chars[position..start].iter().collect::<String>(), &mut out);
        }
        let (backslashes, escaped) = (escapes / 2, escapes % 2 == 1);
        if backslashes > 0 {
            plain(&"\\".repeat(backslashes), &mut out);
            start += backslashes * 2;
        }
        if escaped {
            plain(&format!("[{tag_text}]"), &mut out);
            position = end;
            i = end;
            continue;
        }
        let (name, parameters) = match tag_text.split_once('=') {
            Some((name, parameters)) => (name.to_string(), Some(parameters.to_string())),
            None => (tag_text.clone(), None),
        };
        if let Some(closing) = name.strip_prefix('/') {
            let style_name = crate::py::text::strip(closing);
            if !style_name.is_empty() {
                let wanted = normalize_style(style_name);
                match stack.iter().rposition(|open| *open == wanted) {
                    Some(at) => {
                        stack.remove(at);
                    }
                    None => {
                        let markup = match &parameters {
                            Some(p) => format!("[{name}={p}]"),
                            None => format!("[{name}]"),
                        };
                        return Err(MarkupError(format!(
                            "closing tag '{markup}' at position {start} doesn't match any open tag"
                        )));
                    }
                }
            } else if stack.pop().is_none() {
                return Err(MarkupError(format!(
                    "closing tag '[/]' at position {start} has nothing to close"
                )));
            }
        } else {
            stack.push(normalize_style(&name));
        }
        position = end;
        i = end;
    }
    if position < chars.len() {
        plain(&chars[position..].iter().collect::<String>(), &mut out);
    }
    Ok(out)
}

/// `Panel(text, border_style="green", expand=False)` printed at `width` cells: the rows of the box. The
/// inner width is the longest line of the text (in cells), at most `width - 4`; a box with no room inside
/// has no inner rows.
fn panel_rows(text: &str, width: usize) -> Result<Vec<Line>, MarkupError> {
    let outer = i64::try_from(width).unwrap_or(i64::MAX);
    // Panel: console.measure(Padding(text, (0, 1)), width - 2).maximum. With no room inside, the text is
    // neither measured nor rendered (so its markup is not read either).
    let (child, plain) = if outer - 2 < 1 {
        (0, String::new())
    } else if outer - 4 < 1 {
        (outer - 2, String::new())
    } else {
        let plain = render_markup(text)?;
        let longest = crate::py::text::splitlines(&plain, false)
            .iter()
            .map(|line| line.chars().map(cell_width).sum::<usize>())
            .max()
            .unwrap_or(0);
        let longest = i64::try_from(longest).unwrap_or(i64::MAX);
        ((longest + 2).min(outer - 2), plain)
    };
    let child = usize::try_from(child).unwrap_or(0);
    let inner = child.saturating_sub(2);
    let mut rows = Vec::new();
    let mut top = Line::new();
    append(&mut top, &format!("╭{}╮", "─".repeat(child)), STYLE_GREEN);
    rows.push(top);
    if inner >= 1 {
        let mut text_line = Line::new();
        append(&mut text_line, &plain, Style::NULL);
        for line in wrap_line(&text_line, inner) {
            let cells: usize = line.iter().map(|&(c, _)| cell_width(c)).sum();
            let mut row = Line::new();
            append(&mut row, "│", STYLE_GREEN);
            row.push((' ', Style::NULL));
            row.extend(line);
            row.extend(std::iter::repeat((' ', Style::NULL)).take(inner.saturating_sub(cells)));
            row.push((' ', Style::NULL));
            append(&mut row, "│", STYLE_GREEN);
            rows.push(row);
        }
    }
    let mut bottom = Line::new();
    append(
        &mut bottom,
        &format!("╰{}╯", "─".repeat(child)),
        STYLE_GREEN,
    );
    rows.push(bottom);
    Ok(rows)
}

// ---------------------------------------------------------------------------------------------------
// The console

/// Where one print goes and how it looks.
struct Target {
    width: usize,
    /// None: no styles; Some(no_color): styles, without their colours when NO_COLOR is set.
    colour: Option<bool>,
}

/// rich's choice of styles for stdout: a terminal (TTY_COMPATIBLE, else FORCE_COLOR set and not empty,
/// else stdout is a terminal) that is not `dumb` / `unknown`. NO_COLOR (not empty) keeps the attributes and
/// drops the colours.
fn colour_mode() -> Option<bool> {
    let env = crate::py::env::var;
    let is_terminal = match env("TTY_COMPATIBLE").as_deref() {
        Some("0") => false,
        Some("1") => true,
        _ => match env("FORCE_COLOR") {
            Some(value) => !value.is_empty(),
            None => click::is_tty(click::Stream::Stdout),
        },
    };
    if !is_terminal {
        return None;
    }
    let term = env("TERM").unwrap_or_default().to_lowercase();
    if term == "dumb" || term == "unknown" {
        return None;
    }
    Some(env("NO_COLOR").is_some_and(|value| !value.is_empty()))
}

/// The text of one print: the rows joined by `\n`, with a final `\n`; on a terminal each run of one style
/// is `ESC[<codes>m<text>ESC[0m`.
fn render_rows(rows: &[Line], colour: Option<bool>) -> String {
    let mut out = String::new();
    for row in rows {
        let mut index = 0usize;
        while index < row.len() {
            let style = row[index].1;
            let run_end = row[index..]
                .iter()
                .position(|&(_, s)| s != style)
                .map_or(row.len(), |n| index + n);
            let text: String = row[index..run_end].iter().map(|&(c, _)| c).collect();
            let codes = colour
                .map(|no_color| style.codes(no_color))
                .unwrap_or_default();
            if codes.is_empty() {
                out.push_str(&text);
            } else {
                out.push_str(&format!("\x1b[{codes}m{text}\x1b[0m"));
            }
            index = run_end;
        }
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------------------------------
// Display

/// What the display remembers between events.
#[derive(Default)]
struct DisplayState {
    /// `_last_result_text` (mode result)
    last_result_text: String,
    /// `_pending_text`: the text block held back until the next event.
    pending_text: Option<TextBlock>,
}

/// `caw.display.Display`: mode-aware console display for agent events. `Send + Sync`: one lock (Python's
/// RLock) is held through each handler, so the lines of two threads never mix.
pub struct Display {
    mode: DisplayMode,
    state: Mutex<DisplayState>,
    /// Tests: the width to wrap at and the list each print goes to.
    capture: Option<(usize, Arc<Mutex<Vec<String>>>)>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `f"${x:.4f}"` without the `$`.
fn format_cost(x: f64) -> String {
    if x.is_nan() {
        "nan".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { "inf" } else { "-inf" }.to_string()
    } else {
        format!("{x:.4}")
    }
}

impl Display {
    /// Prints through the click facade's stdout; width and colour are asked at each print.
    pub fn new(mode: DisplayMode) -> Display {
        Display {
            mode,
            state: Mutex::new(DisplayState::default()),
            capture: None,
        }
    }

    /// Tests: nothing is printed; each print is pushed to the list as the text it would write (no colour,
    /// wrapped at `width`, with its final `\n`).
    pub fn capturing(mode: DisplayMode, width: usize) -> (Display, Arc<Mutex<Vec<String>>>) {
        let list = Arc::new(Mutex::new(Vec::new()));
        let display = Display {
            mode,
            state: Mutex::new(DisplayState::default()),
            capture: Some((width, list.clone())),
        };
        (display, list)
    }

    pub fn mode(&self) -> DisplayMode {
        self.mode
    }

    fn target(&self) -> Target {
        match &self.capture {
            Some((width, _)) => Target {
                width: *width,
                colour: None,
            },
            None => Target {
                width: click::terminal_columns(80),
                colour: colour_mode(),
            },
        }
    }

    /// One `console.print`: one write and one flush of stdout.
    fn emit(&self, text: String) -> Result<(), CawError> {
        if let Some((_, list)) = &self.capture {
            lock(list).push(text);
            return Ok(());
        }
        click::stream_write(click::Stream::Stdout, &text).map_err(CawError::Other)?;
        click::stream_flush(click::Stream::Stdout).map_err(CawError::Other)
    }

    /// `console.print(text)`
    fn print(&self, line: &[(char, Style)]) -> Result<(), CawError> {
        let target = self.target();
        let rows = wrap_line(line, target.width);
        self.emit(render_rows(&rows, target.colour))
    }

    /// `console.print(Panel(text, border_style="green", expand=False))`
    fn print_panel(&self, text: &str) -> Result<(), CawError> {
        let target = self.target();
        let rows =
            panel_rows(text, target.width).map_err(|e| CawError::Other(AnyError::from(e)))?;
        self.emit(render_rows(&rows, target.colour))
    }

    /// The metadata line; the caller holds the lock and has checked the mode.
    fn print_metadata(&self, pairs: &[(&str, &str)]) -> Result<(), CawError> {
        let joined: Vec<String> = pairs
            .iter()
            .filter(|(_, value)| !value.is_empty())
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        if joined.is_empty() {
            return Ok(());
        }
        let mut line = Line::new();
        append(&mut line, "[Metadata] ", STYLE_DIM_BOLD);
        append(&mut line, &joined.join("  "), STYLE_DIM);
        self.print(&line)
    }

    /// `_flush_pending_text(bold)`: print the buffered text block, if any.
    fn flush_pending_text(&self, state: &mut DisplayState, bold: bool) -> Result<(), CawError> {
        let Some(block) = state.pending_text.take() else {
            return Ok(());
        };
        let style = if bold { STYLE_BOLD } else { Style::NULL };
        let mut line = Line::new();
        append(&mut line, "[Assistant] ", STYLE_BOLD_BLUE);
        if self.mode == DisplayMode::Full {
            append(&mut line, &block.text, style);
        } else {
            append(&mut line, &truncate(&block.text, 40), style);
        }
        self.print(&line)
    }

    /// `on_metadata(**kwargs)`: the pairs in the given order; a pair with an empty value is left out.
    pub fn on_metadata(&self, pairs: &[(&str, &str)]) -> Result<(), CawError> {
        let _state = lock(&self.state);
        if self.mode == DisplayMode::Off {
            return Ok(());
        }
        self.print_metadata(pairs)
    }

    /// Print the user's message.
    pub fn on_user_message(&self, message: &str) -> Result<(), CawError> {
        let _state = lock(&self.state);
        if matches!(self.mode, DisplayMode::Result | DisplayMode::Off) {
            return Ok(());
        }
        let mut line = Line::new();
        append(&mut line, "[User] ", STYLE_BOLD_GREEN);
        if self.mode == DisplayMode::Full {
            append(&mut line, message, STYLE_BOLD);
        } else {
            append(&mut line, &truncate(message, 40), STYLE_BOLD);
        }
        self.print(&line)
    }

    /// Buffer an assistant text block (printed on the next event or at the turn's end).
    pub fn on_text(&self, block: &TextBlock) -> Result<(), CawError> {
        let mut state = lock(&self.state);
        match self.mode {
            DisplayMode::Off => Ok(()),
            DisplayMode::Result => {
                state.last_result_text = block.text.clone();
                Ok(())
            }
            DisplayMode::Full | DisplayMode::Short => {
                // Flush any previous text block (not the final one, so not bold).
                self.flush_pending_text(&mut state, false)?;
                state.pending_text = Some(block.clone());
                Ok(())
            }
        }
    }

    /// Print a thinking block.
    pub fn on_thinking(&self, block: &ThinkingBlock) -> Result<(), CawError> {
        let _state = lock(&self.state);
        if matches!(self.mode, DisplayMode::Result | DisplayMode::Off) {
            return Ok(());
        }
        let mut line = Line::new();
        append(&mut line, "[Thinking] ", STYLE_DIM_MAGENTA);
        if self.mode == DisplayMode::Full {
            append(&mut line, &block.text, STYLE_DIM);
        } else {
            append(&mut line, &truncate(&block.text, 40), STYLE_DIM);
        }
        self.print(&line)
    }

    /// Print a tool call (its arguments; the result is not known yet).
    pub fn on_tool_call(&self, block: &ToolUse) -> Result<(), CawError> {
        let mut state = lock(&self.state);
        if matches!(self.mode, DisplayMode::Result | DisplayMode::Off) {
            return Ok(());
        }
        self.flush_pending_text(&mut state, false)?;
        let mut line = Line::new();
        append(&mut line, "[Tool] ", STYLE_BOLD_YELLOW);
        append(&mut line, &block.name, STYLE_BOLD_CYAN);
        append(&mut line, " ", Style::NULL);
        if self.mode == DisplayMode::Full {
            let args =
                crate::py::json::dumps(&block.arguments, &crate::py::json::DumpOptions::indent(2));
            append(&mut line, &args, STYLE_DIM);
        } else {
            let args = crate::py::json::dumps(
                &block.arguments,
                &crate::py::json::DumpOptions::default().compact(),
            );
            append(&mut line, &truncate(&args, 40), STYLE_DIM);
        }
        self.print(&line)
    }

    /// Print a tool result (the output is now on the block).
    pub fn on_tool_result(&self, block: &ToolUse) -> Result<(), CawError> {
        let _state = lock(&self.state);
        if matches!(self.mode, DisplayMode::Result | DisplayMode::Off) {
            return Ok(());
        }
        let tag_style = if block.is_error {
            STYLE_BOLD_RED
        } else {
            STYLE_BOLD_YELLOW
        };
        let mut line = Line::new();
        append(&mut line, "[Result] ", tag_style);
        append(&mut line, &block.name, STYLE_BOLD_CYAN);
        if !block.output.is_empty() {
            append(&mut line, "\n", Style::NULL);
            let text = if self.mode == DisplayMode::Full {
                block.output.clone()
            } else {
                first_n_lines(&block.output, 3)
            };
            // ANSI escapes of the output keep their styles; the rest is dim.
            line.extend(from_ansi(&text, STYLE_DIM));
        }
        self.print(&line)
    }

    /// Print the end-of-turn stats, or the deferred result text in a box (mode result).
    pub fn on_turn_end(
        &self,
        result: &str,
        usage: &UsageStats,
        duration_ms: i64,
    ) -> Result<(), CawError> {
        let _ = result;
        let mut state = lock(&self.state);
        match self.mode {
            DisplayMode::Off => Ok(()),
            DisplayMode::Result => {
                if !state.last_result_text.is_empty() {
                    let text = std::mem::take(&mut state.last_result_text);
                    if let Err(e) = self.print_panel(&text) {
                        // Python clears the text only after a print that worked.
                        state.last_result_text = text;
                        return Err(e);
                    }
                }
                Ok(())
            }
            DisplayMode::Full | DisplayMode::Short => {
                // The last text block is the final assistant message: bold.
                self.flush_pending_text(&mut state, true)?;
                let duration = format!("{duration_ms}ms");
                let tokens = format!("{}in/{}out", usage.input_tokens, usage.output_tokens);
                let cost = format!("${}", format_cost(usage.cost_usd));
                let mut pairs: Vec<(&str, &str)> =
                    vec![("duration", &duration), ("tokens", &tokens)];
                if usage.cost_usd != 0.0 {
                    pairs.push(("cost", &cost));
                }
                self.print_metadata(&pairs)
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// The global display (one per process)

/// `_global_display` and `_global_display_resolved`.
#[derive(Default)]
struct GlobalDisplay {
    display: Option<Arc<Display>>,
    resolved: bool,
}

type SharedGlobal = Arc<Mutex<GlobalDisplay>>;

/// The process's state.
static PROCESS_GLOBAL: LazyLock<SharedGlobal> = LazyLock::new(SharedGlobal::default);

/// Tests: a state of their own (`fresh_display_state`).
static GLOBAL_STATE: Patch<SharedGlobal> = Patch::new("caw.display._global_display");

fn global_state() -> SharedGlobal {
    GLOBAL_STATE.get().unwrap_or_else(|| PROCESS_GLOBAL.clone())
}

/// `get_global_display()`: the one display of the process. The first call reads `$CAW_LOG` (default
/// "short") and makes it. A bad word: that first call is Err(Value(..)) and every later call is Ok(None)
/// (Python sets "resolved" before it fails).
pub fn get_global_display() -> Result<Option<Arc<Display>>, CawError> {
    let shared = global_state();
    let mut global = lock(&shared);
    if global.display.is_none() && !global.resolved {
        global.resolved = true;
        let word = crate::py::env::var_or(LOG_ENV_VAR, "short");
        let mode = DisplayMode::parse(&word)?;
        global.display = Some(Arc::new(Display::new(mode)));
    }
    Ok(global.display.clone())
}

/// `set_global_display`: sets or clears it, and marks it resolved.
pub fn set_global_display(display: Option<Arc<Display>>) {
    let shared = global_state();
    let mut global = lock(&shared);
    global.display = display;
    global.resolved = true;
}

/// Tests: an unresolved display state for the calling thread (and the threads `rt` starts from it) until
/// the guard is dropped.
pub fn fresh_display_state() -> DisplayStateGuard {
    DisplayStateGuard {
        _patch: GLOBAL_STATE.set(SharedGlobal::default()),
    }
}

/// Tests: restores the previous display state of the calling thread on drop.
pub struct DisplayStateGuard {
    _patch: PatchGuard,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SESSION: &str = "0f8e1c2a-1234-4abc-8def-0123456789ab";
    const LONG: &str =
        "This is a long answer that goes on well past forty characters, to the end of the line.\nSecond line.";

    fn tool(
        id: &str,
        name: &str,
        arguments: serde_json::Value,
        output: &str,
        is_error: bool,
    ) -> ToolUse {
        ToolUse {
            id: id.into(),
            name: name.into(),
            arguments,
            output: output.into(),
            is_error,
        }
    }

    /// The events probe 09's claude run gives the display, in their order.
    fn claude_run(display: &Display, model_given: bool) {
        let mut pairs = vec![("agent", "claude_code")];
        if model_given {
            pairs.push(("model", "claude-sonnet-4-6"));
        }
        pairs.push(("session", SESSION));
        display.on_metadata(&pairs).unwrap();
        display
            .on_user_message("Explain the module.\nBe brief.")
            .unwrap();
        if !model_given {
            display
                .on_metadata(&[("model", "claude-sonnet-4-6")])
                .unwrap();
        }
        display
            .on_thinking(&ThinkingBlock {
                text: "I should read the file first, then answer [carefully].".into(),
            })
            .unwrap();
        display
            .on_text(&TextBlock {
                text: "Reading.".into(),
            })
            .unwrap();
        let read_args =
            json!({"file_path": "src/a_rather_long_directory_name/module.py", "limit": 20});
        display
            .on_tool_call(&tool("t1", "Read", read_args.clone(), "", false))
            .unwrap();
        display
            .on_tool_result(&tool(
                "t1",
                "Read",
                read_args,
                "line 1\nline 2\nline 3\nline 4\nline 5",
                false,
            ))
            .unwrap();
        display
            .on_tool_call(&tool("t2", "Grep", json!({}), "", false))
            .unwrap();
        display
            .on_tool_result(&tool("t2", "Grep", json!({}), "", true))
            .unwrap();
        display.on_text(&TextBlock { text: LONG.into() }).unwrap();
        let usage = UsageStats {
            input_tokens: 12,
            output_tokens: 34,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cost_usd: 0.01234,
        };
        display.on_turn_end(LONG, &usage, 4321).unwrap();
    }

    fn stdout_lines(list: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        let text = lock(list).concat().replace(SESSION, "<uuid>");
        text.split('\n').map(str::to_string).collect()
    }

    fn run_claude(mode: DisplayMode, model_given: bool) -> Vec<String> {
        let (display, list) = Display::capturing(mode, 80);
        claude_run(&display, model_given);
        stdout_lines(&list)
    }

    #[test]
    fn probe09_claude_short() {
        let expected = [
            "[Metadata] agent=claude_code  model=claude-sonnet-4-6  ",
            "session=<uuid>",
            "[User] Explain the module. Be brief.",
            "[Thinking] I should read the file first, then answ…",
            "[Assistant] Reading.",
            "[Tool] Read {\"file_path\":\"src/a_rather_long_directo…",
            "[Result] Read",
            "line 1",
            "line 2",
            "line 3",
            "… (2 more lines)",
            "[Tool] Grep {}",
            "[Result] Grep",
            "[Assistant] This is a long answer that goes on well…",
            "[Metadata] duration=4321ms  tokens=12in/34out  cost=$0.0123",
            "",
        ];
        assert_eq!(run_claude(DisplayMode::Short, true), expected);
    }

    #[test]
    fn probe09_claude_short_no_model() {
        let lines = run_claude(DisplayMode::Short, false);
        assert_eq!(lines[0], "[Metadata] agent=claude_code  session=<uuid>");
        assert_eq!(lines[1], "[User] Explain the module. Be brief.");
        assert_eq!(lines[2], "[Metadata] model=claude-sonnet-4-6");
        assert_eq!(
            lines[3],
            "[Thinking] I should read the file first, then answ…"
        );
        assert_eq!(lines.len(), 16);
    }

    #[test]
    fn probe09_claude_full() {
        let expected = [
            "[Metadata] agent=claude_code  model=claude-sonnet-4-6  ",
            "session=<uuid>",
            "[User] Explain the module.",
            "Be brief.",
            "[Thinking] I should read the file first, then answer [carefully].",
            "[Assistant] Reading.",
            "[Tool] Read {",
            "  \"file_path\": \"src/a_rather_long_directory_name/module.py\",",
            "  \"limit\": 20",
            "}",
            "[Result] Read",
            "line 1",
            "line 2",
            "line 3",
            "line 4",
            "line 5",
            "[Tool] Grep {}",
            "[Result] Grep",
            "[Assistant] This is a long answer that goes on well past forty characters, to ",
            "the end of the line.",
            "Second line.",
            "[Metadata] duration=4321ms  tokens=12in/34out  cost=$0.0123",
            "",
        ];
        assert_eq!(run_claude(DisplayMode::Full, true), expected);
    }

    #[test]
    fn probe09_claude_result() {
        let expected = [
            "[Metadata] agent=claude_code  model=claude-sonnet-4-6  ",
            "session=<uuid>",
            "╭──────────────────────────────────────────────────────────────────────────────╮",
            "│ This is a long answer that goes on well past forty characters, to the end of │",
            "│ the line.                                                                    │",
            "│ Second line.                                                                 │",
            "╰──────────────────────────────────────────────────────────────────────────────╯",
            "",
        ];
        assert_eq!(run_claude(DisplayMode::Result, true), expected);
    }

    #[test]
    fn probe09_claude_off() {
        assert_eq!(run_claude(DisplayMode::Off, true), [""]);
    }

    #[test]
    fn probe09_codex_short() {
        for (model, cost, last) in [
            (
                "gpt-5.5",
                0.000_75,
                "[Metadata] duration=0ms  tokens=100in/10out  cost=$0.0008",
            ),
            (
                "no-such-model",
                0.0,
                "[Metadata] duration=0ms  tokens=100in/10out",
            ),
        ] {
            let (display, list) = Display::capturing(DisplayMode::Short, 80);
            display
                .on_metadata(&[("agent", "codex"), ("model", model), ("session", SESSION)])
                .unwrap();
            display
                .on_user_message("Explain the module.\nBe brief.")
                .unwrap();
            let args = json!({"command": "ls"});
            display
                .on_tool_call(&tool("i0", "command_execution", args.clone(), "", false))
                .unwrap();
            display
                .on_tool_result(&tool("i0", "command_execution", args, "a.py\n", false))
                .unwrap();
            display
                .on_text(&TextBlock {
                    text: "Done.".into(),
                })
                .unwrap();
            let usage = UsageStats {
                input_tokens: 100,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd: cost,
            };
            display.on_turn_end("Done.", &usage, 0).unwrap();
            let expected = [
                format!("[Metadata] agent=codex  model={model}  "),
                "session=<uuid>".to_string(),
                "[User] Explain the module. Be brief.".to_string(),
                "[Tool] command_execution {\"command\":\"ls\"}".to_string(),
                "[Result] command_execution".to_string(),
                "a.py".to_string(),
                "[Assistant] Done.".to_string(),
                last.to_string(),
                String::new(),
            ];
            assert_eq!(stdout_lines(&list), expected);
        }
    }

    #[test]
    fn global_display_bad_word_then_none() {
        let _env = crate::py::env::isolate();
        let _state = fresh_display_state();
        crate::py::env::set(LOG_ENV_VAR, "bogus");
        match get_global_display() {
            Err(CawError::Value(text)) => assert_eq!(text, "'bogus' is not a valid DisplayMode"),
            _ => panic!("a bad word must fail"),
        }
        assert!(get_global_display().unwrap().is_none());
        assert!(get_global_display().unwrap().is_none());
    }

    #[test]
    fn global_display_default_short_and_empty_word() {
        let _env = crate::py::env::isolate();
        {
            let _state = fresh_display_state();
            crate::py::env::remove(LOG_ENV_VAR);
            let display = get_global_display().unwrap().unwrap();
            assert_eq!(display.mode(), DisplayMode::Short);
            let again = get_global_display().unwrap().unwrap();
            assert!(Arc::ptr_eq(&display, &again));
            set_global_display(None);
            assert!(get_global_display().unwrap().is_none());
        }
        let _state = fresh_display_state();
        crate::py::env::set(LOG_ENV_VAR, "");
        match get_global_display() {
            Err(CawError::Value(text)) => assert_eq!(text, "'' is not a valid DisplayMode"),
            _ => panic!("an empty word must fail"),
        }
        crate::py::env::set(LOG_ENV_VAR, "full");
        assert!(get_global_display().unwrap().is_none());
    }

    #[test]
    fn modes_and_helpers() {
        assert_eq!(DisplayMode::parse("result").unwrap().as_str(), "result");
        assert!(DisplayMode::parse("Full").is_err());
        assert_eq!(truncate("  a\nb  ", 40), "a b");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(first_n_lines("a\nb\nc", 3), "a\nb\nc");
        assert_eq!(first_n_lines("a\r\nb\nc\nd\n", 2), "a\nb\n… (2 more lines)");
    }

    /// Lines recorded with rich at width 20 (and 9).
    #[test]
    fn wrap_like_rich() {
        assert_eq!(
            wrap(&format!("[A] {}", "hello   world  ".repeat(3)), 20),
            ["[A] hello   world  ", "hello   world  hello", "world  "]
        );
        assert_eq!(wrap("x\n", 20), ["x", ""]);
        assert_eq!(wrap("a\x00b\x1bc\rd\x07e", 20), ["a\x00b\x1bcde"]);
        assert_eq!(wrap(&" ".repeat(30), 20), [" ".repeat(20)]);
        let long = format!("aaaa {} cc", "b".repeat(92));
        assert_eq!(
            wrap(&long, 20),
            [
                "aaaa ",
                "bbbbbbbbbbbbbbbbbbbb",
                "bbbbbbbbbbbbbbbbbbbb",
                "bbbbbbbbbbbbbbbbbbbb",
                "bbbbbbbbbbbbbbbbbbbb",
                "bbbbbbbbbbbb cc"
            ]
        );
        assert_eq!(
            wrap("日本語日本語日本語日本語日本語 x", 9),
            ["日本語日", "本語日本", "語日本語", "日本語 x"]
        );
        assert_eq!(wrap("a\tb\tc\t\td", 20), ["a       b       c   ", "d"]);
    }

    fn panel(text: &str, width: usize) -> Result<String, MarkupError> {
        Ok(render_rows(&panel_rows(text, width)?, None))
    }

    /// Boxes recorded with rich at width 20 and 40.
    #[test]
    fn panel_like_rich() {
        assert_eq!(panel(" ", 20).unwrap(), "╭───╮\n│   │\n╰───╯\n");
        assert_eq!(panel("\n", 20).unwrap(), "╭──╮\n╰──╯\n");
        assert_eq!(panel("a\n", 20).unwrap(), "╭───╮\n│ a │\n│   │\n╰───╯\n");
        assert_eq!(panel("[b][/b]", 20).unwrap(), "╭──╮\n╰──╯\n");
        assert_eq!(
            panel("a  b   ", 20).unwrap(),
            "╭─────────╮\n│ a  b    │\n╰─────────╯\n"
        );
        assert_eq!(
            panel(&"x".repeat(30), 20).unwrap(),
            "╭──────────────────╮\n│ xxxxxxxxxxxxxxxx │\n│ xxxxxxxxxxxxxx   │\n╰──────────────────╯\n"
        );
        assert_eq!(
            panel("\x1b[31mred\x1b[0m", 20).unwrap(),
            "╭────────────╮\n│ \x1b[31mred\x1b[0m │\n╰────────────╯\n"
        );
        assert_eq!(
            panel("a [carefully] b [bold]x[/bold] :smile: \\[y] [/] ok", 40).unwrap(),
            "╭───────────────────╮\n│ a  b x \u{1f604} [y]  ok │\n╰───────────────────╯\n"
        );
        assert_eq!(
            panel("x [link=http://a]L[/link] [red]r", 40).unwrap(),
            "╭───────╮\n│ x L r │\n╰───────╯\n"
        );
        let error = panel("x [/oops] y", 40).unwrap_err();
        assert_eq!(
            error.to_string(),
            "closing tag '[/oops]' at position 2 doesn't match any open tag"
        );
        assert_eq!(
            panel("[/] y", 40).unwrap_err().to_string(),
            "closing tag '[/]' at position 0 has nothing to close"
        );
    }

    #[test]
    fn emoji_codes() {
        assert_eq!(emoji_replace("a:zz9:c:smile:"), "a:zz9:c\u{1f604}");
        assert_eq!(emoji_replace(":x-text:"), "\u{274c}\u{fe0e}");
        assert_eq!(
            emoji_replace(":SMILE-emoji: :no such: 10:30"),
            "\u{1f604}\u{fe0f} :no such: 10:30"
        );
        assert_eq!(render_markup("[bold red]x[/red bold] y").unwrap(), "x y");
    }

    #[test]
    fn tool_output_escapes() {
        let line = from_ansi("\x1b[1;31mred\x1b[0m plain\r\nnext\rover\n", STYLE_DIM);
        let plain: String = line.iter().map(|&(c, _)| c).collect();
        assert_eq!(plain, "red plain\nnext\nover");
        assert_eq!(line[0].1.codes(false), "1;2;31");
        assert_eq!(line[4].1.codes(false), "2");
    }

    #[test]
    fn colours_on_a_terminal() {
        let mut line = Line::new();
        append(&mut line, "[Tool] ", STYLE_BOLD_YELLOW);
        append(&mut line, "Read", STYLE_BOLD_CYAN);
        append(&mut line, " ", Style::NULL);
        assert_eq!(
            render_rows(&[line.clone()], Some(false)),
            "\x1b[1;33m[Tool] \x1b[0m\x1b[1;36mRead\x1b[0m \n"
        );
        assert_eq!(
            render_rows(&[line], Some(true)),
            "\x1b[1m[Tool] \x1b[0m\x1b[1mRead\x1b[0m \n"
        );
    }
}
