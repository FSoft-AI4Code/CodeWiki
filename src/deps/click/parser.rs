//! click/parser.py: the option parser, and difflib.get_close_matches.
//!
//! A port of click 8.2.1's `_OptionParser` for the shapes the program declares: options that take one
//! value (`store`), flags (`store_const` with a boolean) and arguments with `nargs=1`.
//! `ignore_unknown_options` is never set and no `token_normalize_func` is given, so those branches are
//! left out.

use std::collections::{HashMap, HashSet};

use super::exceptions::ClickError;
use crate::py::fmt::repr_str;

/// What the command line gave for one destination.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Raw {
    Text(String),
    Flag(bool),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Parsed {
    /// destination -> the last value given
    pub opts: indexmap::IndexMap<String, Raw>,
    /// what is left after the declared arguments
    pub largs: Vec<String>,
    /// the destinations in the order they stood on the line
    pub order: Vec<String>,
}

/// `_Option`: one `add_option` call. `flag_value` is `None` for an option that takes a value.
#[derive(Debug, Clone)]
struct OptSpec {
    dest: String,
    flag_value: Option<bool>,
}

impl OptSpec {
    fn takes_value(&self) -> bool {
        self.flag_value.is_none()
    }
}

/// `_ParsingState`.
struct State {
    parsed: Parsed,
    /// the words not looked at yet (`rargs`), the next one first
    rargs: std::collections::VecDeque<String>,
}

impl State {
    /// `_Option.process` / `_Argument.process`: the value is stored (the last one wins, at the place
    /// of the first) and the destination noted in `order`.
    fn store(&mut self, dest: &str, value: Option<Raw>) {
        if let Some(value) = value {
            self.parsed.opts.insert(dest.to_string(), value);
        }
        self.parsed.order.push(dest.to_string());
    }
}

pub(crate) struct OptionParser {
    allow_interspersed_args: bool,
    /// `_short_opt`: `-o` -> its option
    short_opt: HashMap<String, usize>,
    /// `_long_opt`: `--output` -> its option, in the order they were added (the possibilities of
    /// `NoSuchOption` come in this order)
    long_opt: indexmap::IndexMap<String, usize>,
    /// `_opt_prefixes`: `-`, `--` and the prefixes of the declared names
    opt_prefixes: HashSet<String>,
    options: Vec<OptSpec>,
    /// `_args`: the destinations of the arguments (each `nargs=1`)
    args: Vec<String>,
}

impl OptionParser {
    pub(crate) fn new(allow_interspersed_args: bool) -> OptionParser {
        OptionParser {
            allow_interspersed_args,
            short_opt: HashMap::new(),
            long_opt: indexmap::IndexMap::new(),
            opt_prefixes: ["-", "--"].iter().map(|p| p.to_string()).collect(),
            options: Vec::new(),
            args: Vec::new(),
        }
    }

    /// `_OptionParser.add_option` with `_Option.__init__`: a name with a one-character prefix and a
    /// one-character rest is short, every other name is long. A name without a prefix is a mistake of
    /// the code that declares the command (Python raises ValueError there).
    pub(crate) fn add_option(
        &mut self,
        dest: &str,
        opts: &[String],
        takes_value: bool,
        flag_value: Option<bool>,
    ) {
        let index = self.options.len();
        self.options.push(OptSpec {
            dest: dest.to_string(),
            flag_value: if takes_value {
                None
            } else {
                Some(flag_value.unwrap_or(true))
            },
        });
        for opt in opts {
            let (prefix, value) = split_opt(opt);
            assert!(
                !prefix.is_empty(),
                "Invalid start character for option ({opt})"
            );
            let first: String = prefix.chars().take(1).collect();
            self.opt_prefixes.insert(first);
            if prefix.chars().count() == 1 && value.chars().count() == 1 {
                self.short_opt.insert(opt.clone(), index);
            } else {
                self.opt_prefixes.insert(prefix);
                self.long_opt.insert(opt.clone(), index);
            }
        }
    }

    pub(crate) fn add_argument(&mut self, dest: &str) {
        self.args.push(dest.to_string());
    }

    /// `_OptionParser.parse_args`: the options first, then the arguments.
    pub(crate) fn parse_args(&self, args: &[String]) -> Result<Parsed, ClickError> {
        let mut state = self.new_state(args);
        self.process_args_for_options(&mut state)?;
        self.process_args_for_args(&mut state);
        Ok(state.parsed)
    }

    /// `parse_args` under `ctx.resilient_parsing`: a usage error stops the parse and what was found
    /// before it is returned (shell completion parses lines that are not finished).
    pub(crate) fn parse_args_resilient(&self, args: &[String]) -> Parsed {
        let mut state = self.new_state(args);
        if self.process_args_for_options(&mut state).is_ok() {
            self.process_args_for_args(&mut state);
        }
        state.parsed
    }

    fn new_state(&self, args: &[String]) -> State {
        State {
            parsed: Parsed::default(),
            rargs: args.iter().cloned().collect(),
        }
    }

    /// `_process_args_for_args` with `_unpack_args` for arguments of `nargs=1`: each takes the next
    /// word of `largs + rargs` (none when they are used up); the rest is `largs`.
    fn process_args_for_args(&self, state: &mut State) {
        let mut rest: std::collections::VecDeque<String> = std::mem::take(&mut state.parsed.largs)
            .into_iter()
            .collect();
        rest.extend(state.rargs.drain(..));
        for dest in &self.args {
            let value = rest.pop_front().map(Raw::Text);
            state.store(dest, value);
        }
        state.parsed.largs = rest.into_iter().collect();
    }

    /// `_process_args_for_options`.
    fn process_args_for_options(&self, state: &mut State) -> Result<(), ClickError> {
        while let Some(arg) = state.rargs.pop_front() {
            if arg == "--" {
                return Ok(());
            }
            let first: String = arg.chars().take(1).collect();
            if self.opt_prefixes.contains(&first) && arg.chars().count() > 1 {
                self.process_opts(&arg, state)?;
            } else if self.allow_interspersed_args {
                state.parsed.largs.push(arg);
            } else {
                state.rargs.push_front(arg);
                return Ok(());
            }
        }
        Ok(())
    }

    /// `_process_opts`: the word as a long option (with a value after `=`), else, when its prefix is
    /// one character, as joined short options.
    fn process_opts(&self, arg: &str, state: &mut State) -> Result<(), ClickError> {
        let (long_opt, explicit_value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        match self.match_long_opt(long_opt, explicit_value, state) {
            Err(error @ ClickError::NoSuchOption { .. }) => {
                // A word with a two-character prefix (`--foo`) is never tried as short options.
                let two: String = arg.chars().take(2).collect();
                if self.opt_prefixes.contains(&two) {
                    return Err(error);
                }
                self.match_short_opt(arg, state)
            }
            other => other,
        }
    }

    /// `_match_long_opt`.
    fn match_long_opt(
        &self,
        opt: &str,
        explicit_value: Option<&str>,
        state: &mut State,
    ) -> Result<(), ClickError> {
        let Some(&index) = self.long_opt.get(opt) else {
            let names: Vec<String> = self.long_opt.keys().cloned().collect();
            return Err(ClickError::NoSuchOption {
                option_name: opt.to_string(),
                possibilities: get_close_matches(opt, &names, 3, 0.6),
            });
        };
        let option = &self.options[index];
        let value = match option.flag_value {
            None => {
                if let Some(value) = explicit_value {
                    state.rargs.push_front(value.to_string());
                }
                Raw::Text(self.get_value_from_state(opt, state)?)
            }
            Some(_) if explicit_value.is_some() => {
                return Err(ClickError::BadOptionUsage {
                    option_name: opt.to_string(),
                    message: format!("Option {} does not take a value.", repr_str(opt)),
                });
            }
            Some(flag) => Raw::Flag(flag),
        };
        state.store(&option.dest, Some(value));
        Ok(())
    }

    /// `_match_short_opt`: each character after the prefix is a short option; one that takes a value
    /// takes the rest of the word, or the next word when the rest is empty.
    fn match_short_opt(&self, arg: &str, state: &mut State) -> Result<(), ClickError> {
        let chars: Vec<char> = arg.chars().collect();
        let prefix = chars[0];
        for (pos, ch) in chars.iter().enumerate().skip(1) {
            let opt = format!("{prefix}{ch}");
            let Some(&index) = self.short_opt.get(&opt) else {
                return Err(ClickError::NoSuchOption {
                    option_name: opt,
                    possibilities: Vec::new(),
                });
            };
            let option = &self.options[index];
            if option.takes_value() {
                let rest: String = chars[pos + 1..].iter().collect();
                let stop = !rest.is_empty();
                if stop {
                    state.rargs.push_front(rest);
                }
                let value = self.get_value_from_state(&opt, state)?;
                state.store(&option.dest, Some(Raw::Text(value)));
                if stop {
                    break;
                }
            } else {
                state.store(&option.dest, option.flag_value.map(Raw::Flag));
            }
        }
        Ok(())
    }

    /// `_get_value_from_state` for `nargs=1` (no option of the program may omit its value): the next
    /// word, whatever it looks like.
    fn get_value_from_state(
        &self,
        option_name: &str,
        state: &mut State,
    ) -> Result<String, ClickError> {
        state
            .rargs
            .pop_front()
            .ok_or_else(|| ClickError::BadOptionUsage {
                option_name: option_name.to_string(),
                message: format!("Option {} requires an argument.", repr_str(option_name)),
            })
    }
}

/// `_split_opt`: ("--", "name"), ("-", "o"), ("", "word")
pub(crate) fn split_opt(opt: &str) -> (String, String) {
    let mut chars = opt.chars();
    let Some(first) = chars.next() else {
        return (String::new(), String::new());
    };
    if first.is_alphanumeric() {
        return (String::new(), opt.to_string());
    }
    let rest = chars.as_str();
    match rest.strip_prefix(first) {
        Some(after) => (format!("{first}{first}"), after.to_string()),
        None => (first.to_string(), rest.to_string()),
    }
}

/// difflib.get_close_matches(word, possibilities, n, cutoff)
///
/// The ratio of each possibility `x` is that of `SequenceMatcher(None, x, word)` (seq1 is the
/// possibility, seq2 the word: the ratio is not symmetric); those at or above `cutoff` are kept and
/// the best `n` are returned by (ratio, text), highest first (`heapq.nlargest`). The pre-filters
/// `real_quick_ratio` and `quick_ratio` are upper bounds of `ratio` and change nothing.
pub(crate) fn get_close_matches(
    word: &str,
    possibilities: &[String],
    n: usize,
    cutoff: f64,
) -> Vec<String> {
    let word_chars: Vec<char> = word.chars().collect();
    let mut scored: Vec<(f64, &String)> = possibilities
        .iter()
        .filter_map(|x| {
            let x_chars: Vec<char> = x.chars().collect();
            let ratio = crate::py::difflib::sequence_ratio(&x_chars, &word_chars);
            (ratio >= cutoff).then_some((ratio, x))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(a.1)));
    scored.into_iter().take(n).map(|(_, x)| x.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// The parser click builds for `generate` of cli_mirror.py (the options in declaration order,
    /// then `--help`).
    fn generate_parser() -> OptionParser {
        let mut p = OptionParser::new(true);
        let value = |p: &mut OptionParser, dest: &str, opts: &[&str]| {
            p.add_option(dest, &names(opts), true, None)
        };
        let flag = |p: &mut OptionParser, dest: &str, opts: &[&str]| {
            p.add_option(dest, &names(opts), false, Some(true))
        };
        let pair = |p: &mut OptionParser, dest: &str, on: &str, off: &str| {
            p.add_option(dest, &names(&[on]), false, Some(true));
            p.add_option(dest, &names(&[off]), false, Some(false));
        };
        value(&mut p, "output", &["--output", "-o"]);
        flag(&mut p, "create_branch", &["--create-branch"]);
        value(&mut p, "techdocs_dir", &["--techdocs-dir"]);
        value(&mut p, "include", &["--include", "-i"]);
        value(&mut p, "doc_type", &["--doc-type", "-t"]);
        value(&mut p, "language", &["--language", "-l"]);
        pair(&mut p, "use_gitignore", "--use-gitignore", "--no-gitignore");
        flag(&mut p, "verbose", &["--verbose", "-v"]);
        value(&mut p, "max_tokens", &["--max-tokens"]);
        value(&mut p, "min_token_per_module", &["--min-token-per-module"]);
        value(&mut p, "agent_retries", &["--agent-retries"]);
        value(&mut p, "main_model", &["--main-model"]);
        pair(&mut p, "artifacts", "--artifacts", "--no-artifacts");
        value(
            &mut p,
            "artifact_token_budget",
            &["--artifact-token-budget"],
        );
        flag(&mut p, "update", &["--update"]);
        value(&mut p, "update_rung", &["--update-rung"]);
        value(&mut p, "tau_ren", &["--tau-ren"]);
        value(&mut p, "k_hop", &["--k-hop"]);
        flag(&mut p, "no_ownership_closure", &["--no-ownership-closure"]);
        value(&mut p, "compare_to", &["--compare-to"]);
        flag(&mut p, "help", &["--help"]);
        p
    }

    /// `config set` of cli_mirror.py.
    fn config_set_parser() -> OptionParser {
        let mut p = OptionParser::new(true);
        for (dest, opt) in [
            ("api_key", "--api-key"),
            ("base_url", "--base-url"),
            ("max_tokens", "--max-tokens"),
            ("min_token_per_module", "--min-token-per-module"),
            ("max_token_per_leaf_module", "--max-token-per-leaf-module"),
            ("provider", "--provider"),
            ("google_location", "--google-location"),
        ] {
            p.add_option(dest, &names(&[opt]), true, None);
        }
        p.add_option(
            "use_gitignore",
            &names(&["--use-gitignore"]),
            false,
            Some(true),
        );
        p.add_option(
            "use_gitignore",
            &names(&["--no-gitignore"]),
            false,
            Some(false),
        );
        p.add_option(
            "prompt_caching",
            &names(&["--prompt-caching"]),
            false,
            Some(true),
        );
        p.add_option(
            "prompt_caching",
            &names(&["--no-prompt-caching"]),
            false,
            Some(false),
        );
        p.add_option("help", &names(&["--help"]), false, Some(true));
        p
    }

    /// The root group: `--version`, `--help`, options end at the subcommand.
    fn root_parser() -> OptionParser {
        let mut p = OptionParser::new(false);
        p.add_option("version", &names(&["--version"]), false, Some(true));
        p.add_option("help", &names(&["--help"]), false, Some(true));
        p
    }

    fn text(s: &str) -> Raw {
        Raw::Text(s.to_string())
    }

    fn parse(p: &OptionParser, args: &[&str]) -> Result<Parsed, ClickError> {
        p.parse_args(&names(args))
    }

    fn opts(parsed: &Parsed) -> Vec<(String, Raw)> {
        parsed
            .opts
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn pairs(items: &[(&str, Raw)]) -> Vec<(String, Raw)> {
        items
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn option_forms_match_recorded() {
        let p = generate_parser();
        let t = Raw::Flag(true);
        let f = Raw::Flag(false);
        // p07_parsed_options: the values given on the line (before the types convert them)
        let cases: Vec<(Vec<&str>, Vec<(&str, Raw)>)> = vec![
            (vec![], vec![]),
            (
                vec!["--output", "out", "--create-branch", "--verbose"],
                vec![
                    ("output", text("out")),
                    ("create_branch", t.clone()),
                    ("verbose", t.clone()),
                ],
            ),
            (vec!["--output=out"], vec![("output", text("out"))]),
            (vec!["--output="], vec![("output", text(""))]),
            (vec!["-o", "out"], vec![("output", text("out"))]),
            (vec!["-oout"], vec![("output", text("out"))]),
            (vec!["-o=out"], vec![("output", text("=out"))]),
            (
                vec!["-vo", "out"],
                vec![("verbose", t.clone()), ("output", text("out"))],
            ),
            (
                vec!["-vi", "*.cs,*.py", "-t", "api"],
                vec![
                    ("verbose", t.clone()),
                    ("include", text("*.cs,*.py")),
                    ("doc_type", text("api")),
                ],
            ),
            (vec!["-vv"], vec![("verbose", t.clone())]),
            (
                vec!["--output", "a", "--output", "b"],
                vec![("output", text("b"))],
            ),
            (
                vec!["--output", "--verbose"],
                vec![("output", text("--verbose"))],
            ),
            (vec!["--output", "-v"], vec![("output", text("-v"))]),
            (
                vec!["--output", "--", "--verbose"],
                vec![("output", text("--")), ("verbose", t.clone())],
            ),
            (vec!["--"], vec![]),
            (
                vec!["--output", "~/docs/../x"],
                vec![("output", text("~/docs/../x"))],
            ),
            (
                vec!["--output", "with space/and\ttab"],
                vec![("output", text("with space/and\ttab"))],
            ),
            (
                vec!["--techdocs-dir", "td"],
                vec![("techdocs_dir", text("td"))],
            ),
            (vec!["--include", ""], vec![("include", text(""))]),
            (
                vec!["--language", "日本語"],
                vec![("language", text("日本語"))],
            ),
            (
                vec!["--main-model", "claude-haiku-5-5", "--compare-to", "abc123"],
                vec![
                    ("main_model", text("claude-haiku-5-5")),
                    ("compare_to", text("abc123")),
                ],
            ),
            (vec!["--use-gitignore"], vec![("use_gitignore", t.clone())]),
            (vec!["--no-gitignore"], vec![("use_gitignore", f.clone())]),
            (
                vec!["--use-gitignore", "--no-gitignore"],
                vec![("use_gitignore", f.clone())],
            ),
            (
                vec!["--no-gitignore", "--use-gitignore"],
                vec![("use_gitignore", t.clone())],
            ),
            (vec!["--no-artifacts"], vec![("artifacts", f.clone())]),
            (vec!["--artifacts"], vec![("artifacts", t.clone())]),
            (
                vec!["--no-artifacts", "--artifacts"],
                vec![("artifacts", t.clone())],
            ),
            (
                vec!["--no-ownership-closure", "--update"],
                vec![("no_ownership_closure", t.clone()), ("update", t.clone())],
            ),
            (vec!["--update", "--update"], vec![("update", t.clone())]),
            (vec!["--doc-type", "API"], vec![("doc_type", text("API"))]),
            (
                vec!["--update-rung", "3b"],
                vec![("update_rung", text("3b"))],
            ),
            (vec!["--update-rung=0"], vec![("update_rung", text("0"))]),
            (
                vec!["--update-rung", "1", "--update-rung", "2"],
                vec![("update_rung", text("2"))],
            ),
        ];
        for (args, want) in cases {
            let got = parse(&p, &args).unwrap_or_else(|e| panic!("{args:?}: {e}"));
            assert_eq!(opts(&got), pairs(&want), "{args:?}");
            assert!(got.largs.is_empty(), "{args:?}: {:?}", got.largs);
        }

        // `-- --verbose`: the word after `--` is left over (click then says `Got unexpected extra
        // argument (--verbose)`).
        let got = parse(&p, &["--", "--verbose"]).unwrap();
        assert!(got.opts.is_empty());
        assert_eq!(got.largs, names(&["--verbose"]));
        // too many arguments are left in largs
        assert_eq!(
            parse(&p, &["one", "two"]).unwrap().largs,
            names(&["one", "two"])
        );

        // the order: every time a name stood on the line
        let got = parse(&p, &["--update", "-vo", "x", "--update"]).unwrap();
        assert_eq!(got.order, names(&["update", "verbose", "output", "update"]));
        assert_eq!(
            opts(&got),
            pairs(&[
                ("update", t.clone()),
                ("verbose", t.clone()),
                ("output", text("x"))
            ])
        );
    }

    #[test]
    fn group_options_stop_at_the_subcommand() {
        let p = root_parser();
        let got = parse(&p, &["generate", "--verbose", "--help"]).unwrap();
        assert!(got.opts.is_empty());
        assert_eq!(got.largs, names(&["generate", "--verbose", "--help"]));
        let got = parse(&p, &["--help", "config", "set"]).unwrap();
        assert_eq!(opts(&got), pairs(&[("help", Raw::Flag(true))]));
        assert_eq!(got.largs, names(&["config", "set"]));
        // `codewiki --bogus nosuch`: the option is looked at first
        assert!(matches!(
            parse(&p, &["--bogus", "nosuch"]),
            Err(ClickError::NoSuchOption { ref option_name, ref possibilities })
                if option_name == "--bogus" && possibilities.is_empty()
        ));
        // `codewiki nosuch --bogus`: the options end at the first word
        assert_eq!(
            parse(&p, &["nosuch", "--bogus"]).unwrap().largs,
            names(&["nosuch", "--bogus"])
        );
    }

    #[test]
    fn arguments_take_the_words_left() {
        // `techdocs DOCS_DIR [OUT_DIR]` and `config pricing set MODEL`
        let mut p = OptionParser::new(true);
        p.add_argument("docs_dir");
        p.add_argument("out_dir");
        p.add_option("site_name", &names(&["--site-name"]), true, None);
        let got = parse(&p, &["a", "--site-name", "s", "b", "c"]).unwrap();
        assert_eq!(
            opts(&got),
            pairs(&[
                ("site_name", text("s")),
                ("docs_dir", text("a")),
                ("out_dir", text("b"))
            ])
        );
        assert_eq!(got.largs, names(&["c"]));
        assert_eq!(got.order, names(&["site_name", "docs_dir", "out_dir"]));
        // a missing argument has no value but is in the order
        let got = parse(&p, &["a"]).unwrap();
        assert_eq!(opts(&got), pairs(&[("docs_dir", text("a"))]));
        assert_eq!(got.order, names(&["docs_dir", "out_dir"]));
        // the words after `--` are arguments too
        let got = parse(&p, &["--", "--site-name"]).unwrap();
        assert_eq!(opts(&got), pairs(&[("docs_dir", text("--site-name"))]));
        // resilient parsing keeps what came before the error
        let got = p.parse_args_resilient(&names(&["--site-name", "s", "--bogus", "a"]));
        assert_eq!(opts(&got), pairs(&[("site_name", text("s"))]));
    }

    fn no_such(result: Result<Parsed, ClickError>) -> (String, Vec<String>) {
        match result {
            Err(ClickError::NoSuchOption {
                option_name,
                possibilities,
            }) => (option_name, possibilities),
            other => panic!("not NoSuchOption: {other:?}"),
        }
    }

    fn bad_usage(result: Result<Parsed, ClickError>) -> (String, String) {
        match result {
            Err(ClickError::BadOptionUsage {
                option_name,
                message,
            }) => (option_name, message),
            other => panic!("not BadOptionUsage: {other:?}"),
        }
    }

    #[test]
    fn unknown_and_misused_options_give_click_errors() {
        let g = generate_parser();
        let c = config_set_parser();
        let r = root_parser();
        // p06: the unknown options and click's guesses (in get_close_matches' order)
        let cases: Vec<(&OptionParser, Vec<&str>, &str, Vec<&str>)> = vec![
            (&r, vec!["--bogus"], "--bogus", vec![]),
            (&g, vec!["--bogus"], "--bogus", vec!["--verbose"]),
            (
                &g,
                vec!["--outptu", "x"],
                "--outptu",
                vec!["--output", "--update"],
            ),
            (&g, vec!["--verbos"], "--verbos", vec!["--verbose"]),
            (&g, vec!["--no-cach"], "--no-cach", vec!["--no-artifacts"]),
            (
                &g,
                vec!["--output-dir", "x"],
                "--output-dir",
                vec!["--output"],
            ),
            (
                &g,
                vec!["--update-run", "1"],
                "--update-run",
                vec!["--update-rung", "--update"],
            ),
            (&g, vec!["-x"], "-x", vec![]),
            (&g, vec!["-vx"], "-x", vec![]),
            (&g, vec!["--Verbose"], "--Verbose", vec!["--verbose"]),
            (&c, vec!["--apikey", "k"], "--apikey", vec!["--api-key"]),
            (
                &c,
                vec!["--gitignore"],
                "--gitignore",
                vec!["--no-gitignore", "--use-gitignore"],
            ),
            (
                &g,
                vec!["--max-tokens", "abc", "--bogus"],
                "--bogus",
                vec!["--verbose"],
            ),
        ];
        for (p, args, name, want) in cases {
            let (got_name, got) = no_such(parse(p, &args));
            assert_eq!(got_name, name, "{args:?}");
            assert_eq!(got, names(&want), "{args:?}");
        }

        // an option without its value
        for (p, args, name) in [
            (&g, vec!["--output"], "--output"),
            (&g, vec!["-o"], "-o"),
            (&g, vec!["--max-tokens"], "--max-tokens"),
            (&g, vec!["-vo"], "-o"),
        ] {
            let (got_name, message) = bad_usage(parse(p, &args));
            assert_eq!(got_name, name);
            assert_eq!(message, format!("Option '{name}' requires an argument."));
        }

        // a flag given a value
        for (p, args, name) in [
            (&g, vec!["--verbose=1"], "--verbose"),
            (&g, vec!["--use-gitignore=yes"], "--use-gitignore"),
            (&c, vec!["--prompt-caching="], "--prompt-caching"),
        ] {
            let (got_name, message) = bad_usage(parse(p, &args));
            assert_eq!(got_name, name);
            assert_eq!(message, format!("Option '{name}' does not take a value."));
        }

        // `-v=x`: no long `-v`, so the characters are short options: `-v`, then `-=`
        let (name, possibilities) = no_such(parse(&g, &["-v=x"]));
        assert_eq!(name, "-=");
        assert!(possibilities.is_empty());
    }

    #[test]
    fn close_matches_follow_difflib() {
        // values from CPython 3.12's difflib.get_close_matches
        let fruit = names(&["ape", "apple", "peach", "puppy"]);
        assert_eq!(
            get_close_matches("appel", &fruit, 3, 0.6),
            names(&["apple", "ape"])
        );
        let wheels = names(&["while", "wheel", "whale", "wheeled", "whl"]);
        assert_eq!(
            get_close_matches("wheel", &wheels, 2, 0.5),
            names(&["wheel", "wheeled"])
        );
        // ties: the text decides, highest first
        let ab = names(&["ba", "ab", "b", "a"]);
        assert_eq!(
            get_close_matches("ab", &ab, 4, 0.0),
            names(&["ab", "b", "a", "ba"])
        );
        let abc = names(&["xbc", "abx", "axc"]);
        assert_eq!(
            get_close_matches("abc", &abc, 3, 0.6),
            names(&["xbc", "axc", "abx"])
        );
        // characters, not bytes
        let jp = names(&["日本語", "本日"]);
        assert_eq!(
            get_close_matches("日本", &jp, 3, 0.5),
            names(&["日本語", "本日"])
        );
        // the long options of `generate` and `config set`
        let g: Vec<String> = generate_parser().long_opt.keys().cloned().collect();
        let c: Vec<String> = config_set_parser().long_opt.keys().cloned().collect();
        assert_eq!(
            get_close_matches("--token", &g, 3, 0.6),
            names(&["--max-tokens", "--tau-ren"])
        );
        assert_eq!(
            get_close_matches("--max-token", &c, 3, 0.6),
            names(&["--max-tokens", "--api-key"])
        );
        assert!(get_close_matches("-x", &g, 3, 0.6).is_empty());
    }

    #[test]
    fn split_opt_matches_click() {
        let s = |o: &str| {
            let (a, b) = split_opt(o);
            (a, b)
        };
        assert_eq!(s("--output"), ("--".to_string(), "output".to_string()));
        assert_eq!(s("-o"), ("-".to_string(), "o".to_string()));
        assert_eq!(s("word"), (String::new(), "word".to_string()));
        assert_eq!(s("/debug"), ("/".to_string(), "debug".to_string()));
        assert_eq!(s("//x"), ("//".to_string(), "x".to_string()));
        assert_eq!(s(""), (String::new(), String::new()));
    }
}
