//! Facade for the Python library mermaid-py 0.8.0: the constructor `mermaid.Mermaid(script)`.

use base64::engine::general_purpose::URL_SAFE;
use base64::Engine as _;

use crate::deps::requests::{RequestError, Response, Transport};

/// The diagram server when the environment variable `MERMAID_INK_SERVER` is not set.
pub const DEFAULT_SERVER: &str = "https://mermaid.ink";

/// `mermaid.Mermaid` after its constructor: the two answers of the diagram server, as they came.
/// Plain data (`Send`), so it can be handed from the thread that made the call to the one that waits.
#[derive(Debug, Clone, PartialEq)]
pub struct Mermaid {
    /// `diagram.svg_response`: the answer of the first GET, `<server>/svg/<base64>`. Unchanged.
    pub svg_response: Response,
    /// `diagram.img_response`: the answer of the second GET, `<server>/img/<base64>`. Unchanged.
    pub img_response: Response,
}

impl Mermaid {
    /// `mermaid.Mermaid(script)`: base64 (URL-safe, padded) of the script, the server from
    /// `MERMAID_INK_SERVER` (else `DEFAULT_SERVER`), then GET `/svg/..` and GET `/img/..`.
    /// Ok whatever the status; Err: the error of the GET that failed, unchanged.
    pub fn new(script: &str, http: &dyn Transport) -> Result<Mermaid, RequestError> {
        Mermaid::with_server(script, &server_address(), http)
    }

    /// The same work with the server given (the tests call it).
    fn with_server(
        script: &str,
        server: &str,
        http: &dyn Transport,
    ) -> Result<Mermaid, RequestError> {
        let diagram = process_diagram(script);
        // svg first, then img; an error status is an answer, a failed GET ends the call as it is
        let svg_response = http.get(&format!("{server}/svg/{diagram}"))?;
        let img_response = http.get(&format!("{server}/img/{diagram}"))?;
        Ok(Mermaid {
            svg_response,
            img_response,
        })
    }
}

/// `Mermaid._process_diagram`: URL-safe base64 of the UTF-8 bytes, `=` padding kept.
fn process_diagram(script: &str) -> String {
    URL_SAFE.encode(script.as_bytes())
}

/// `os.getenv("MERMAID_INK_SERVER", "https://mermaid.ink")`, read through `crate::py::env::var`.
/// Set but empty is NOT the default: only a missing variable is.
fn server_address() -> String {
    crate::py::env::var("MERMAID_INK_SERVER").unwrap_or_else(|| DEFAULT_SERVER.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type Answer = Box<dyn Fn(usize) -> Result<Response, RequestError> + Send + Sync>;

    /// Stands for `monkeypatch.setattr(requests, "get", fake)`: keeps the URLs it was asked for and
    /// gives the answer of call number `n` (0 is the first).
    struct FakeTransport {
        urls: Mutex<Vec<String>>,
        answer: Answer,
    }

    impl FakeTransport {
        fn new(
            answer: impl Fn(usize) -> Result<Response, RequestError> + Send + Sync + 'static,
        ) -> Self {
            FakeTransport {
                urls: Mutex::new(Vec::new()),
                answer: Box::new(answer),
            }
        }

        fn ok() -> Self {
            FakeTransport::new(|n| Ok(response(200, if n == 0 { "<svg></svg>" } else { "JFIF" })))
        }

        fn urls(&self) -> Vec<String> {
            self.urls.lock().unwrap().clone()
        }
    }

    impl Transport for FakeTransport {
        fn get(&self, url: &str) -> Result<Response, RequestError> {
            let n = {
                let mut urls = self.urls.lock().unwrap();
                urls.push(url.to_string());
                urls.len() - 1
            };
            (self.answer)(n)
        }
    }

    fn response(status: u16, body: &str) -> Response {
        Response {
            status_code: Some(status),
            content: Some(body.as_bytes().to_vec()),
            encoding: Some("utf-8".to_string()),
        }
    }

    /// The script `graph TD\nA-->B` of the server cases of probe 01, and its base64.
    const GRAPH: &str = "graph TD\nA-->B";
    const GRAPH_B64: &str = "Z3JhcGggVEQKQS0tPkI=";

    #[test]
    fn base64_is_url_safe_with_padding() {
        // (script, `_diagram` of recorded.json, probe 01)
        let cases: &[(&str, &str)] = &[
            ("flowchart TD\nA-->B", "Zmxvd2NoYXJ0IFRECkEtLT5C"),
            ("flowchart TD\nC{msg.error()?}", "Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="),
            ("flowchart TD\nC{\"msg.error()?\"}", "Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"),
            ("abc", "YWJj"),
            ("ab", "YWI="),
            ("a", "YQ=="),
            ("", ""),
            ("\u{fb}\u{ef}\u{be}", "w7vDr8K-"),
            ("???~~~", "Pz8_fn5-"),
            (
                "graph LR\n  A[\"n\u{153}ud \u{ab}\u{e9}\u{bb}\"] --> B[\u{65e5}\u{672c}\u{8a9e} \u{1f680}]",
                "Z3JhcGggTFIKICBBWyJuxZN1ZCDCq8OpwrsiXSAtLT4gQlvml6XmnKzoqp4g8J-agF0=",
            ),
            ("graph TD\r\n\tA --> B\r\n", "Z3JhcGggVEQNCglBIC0tPiBCDQo="),
            ("  \n graph TD\n  A-->B \n\n", "ICAKIGdyYXBoIFRECiAgQS0tPkIgCgo="),
            (
                "---\ntitle: T\n---\nsequenceDiagram\n  Alice->>Bob: Hi? a=b&c=d #x",
                "LS0tCnRpdGxlOiBUCi0tLQpzZXF1ZW5jZURpYWdyYW0KICBBbGljZS0-PkJvYjogSGk_IGE9YiZjPWQgI3g=",
            ),
            (GRAPH, GRAPH_B64),
        ];
        for (script, expected) in cases {
            assert_eq!(process_diagram(script), *expected, "script {script:?}");
        }
        // a long script: one line of base64, no line break
        let long: String = (0..40)
            .map(|i| format!("  N{i}[Node number {i}] --> N{}\n", i + 1))
            .collect();
        let encoded = process_diagram(&format!("flowchart TD\n{}", long.trim_end_matches('\n')));
        assert!(!encoded.contains('\n'));
        assert!(encoded.ends_with("IE40MA=="), "{encoded}");
    }

    #[test]
    fn two_gets_svg_then_img() {
        let fake = FakeTransport::ok();
        let diagram =
            Mermaid::with_server("flowchart TD\nA-->B", "https://mermaid.ink", &fake).unwrap();
        assert_eq!(
            fake.urls(),
            vec![
                "https://mermaid.ink/svg/Zmxvd2NoYXJ0IFRECkEtLT5C".to_string(),
                "https://mermaid.ink/img/Zmxvd2NoYXJ0IFRECkEtLT5C".to_string(),
            ]
        );
        assert_eq!(diagram.svg_response, response(200, "<svg></svg>"));
        assert_eq!(diagram.img_response, response(200, "JFIF"));

        let fake = FakeTransport::ok();
        Mermaid::with_server("", "https://mermaid.ink", &fake).unwrap();
        assert_eq!(
            fake.urls(),
            vec![
                "https://mermaid.ink/svg/".to_string(),
                "https://mermaid.ink/img/".to_string()
            ]
        );
    }

    #[test]
    fn server_is_glued_as_it_is() {
        // (server, first URL, second URL), probe 01 server_*
        let cases: &[(&str, &str, &str)] = &[
            (
                "http://127.0.0.1:3000",
                "http://127.0.0.1:3000/svg/Z3JhcGggVEQKQS0tPkI=",
                "http://127.0.0.1:3000/img/Z3JhcGggVEQKQS0tPkI=",
            ),
            (
                "http://127.0.0.1:3000/",
                "http://127.0.0.1:3000//svg/Z3JhcGggVEQKQS0tPkI=",
                "http://127.0.0.1:3000//img/Z3JhcGggVEQKQS0tPkI=",
            ),
            (
                "https://ink.example.org/mermaid",
                "https://ink.example.org/mermaid/svg/Z3JhcGggVEQKQS0tPkI=",
                "https://ink.example.org/mermaid/img/Z3JhcGggVEQKQS0tPkI=",
            ),
            (
                "ink.example.org",
                "ink.example.org/svg/Z3JhcGggVEQKQS0tPkI=",
                "ink.example.org/img/Z3JhcGggVEQKQS0tPkI=",
            ),
            ("", "/svg/Z3JhcGggVEQKQS0tPkI=", "/img/Z3JhcGggVEQKQS0tPkI="),
            (
                "  http://127.0.0.1:3000  ",
                "  http://127.0.0.1:3000  /svg/Z3JhcGggVEQKQS0tPkI=",
                "  http://127.0.0.1:3000  /img/Z3JhcGggVEQKQS0tPkI=",
            ),
        ];
        for (server, svg, img) in cases {
            let fake = FakeTransport::ok();
            Mermaid::with_server(GRAPH, server, &fake).unwrap();
            assert_eq!(
                fake.urls(),
                vec![svg.to_string(), img.to_string()],
                "server {server:?}"
            );
        }
    }

    #[test]
    fn error_status_is_an_answer() {
        // (svg status, svg body, img status, img body), probe 02
        let parse_error = "Parse error on line 2: expected DIAMOND_STOP, got 'PS'";
        let cases: &[(u16, &str, u16, &str)] = &[
            (200, "<svg></svg>", 400, parse_error),
            (400, parse_error, 200, "JFIF"),
            (503, "Service Unavailable", 400, parse_error),
            (400, parse_error, 400, parse_error),
            (500, "", 500, ""),
        ];
        for &(svg_status, svg_body, img_status, img_body) in cases {
            let fake = FakeTransport::new(move |n| {
                Ok(if n == 0 {
                    response(svg_status, svg_body)
                } else {
                    response(img_status, img_body)
                })
            });
            let diagram = Mermaid::with_server(GRAPH, DEFAULT_SERVER, &fake).unwrap();
            assert_eq!(fake.urls().len(), 2);
            assert_eq!(diagram.svg_response, response(svg_status, svg_body));
            assert_eq!(diagram.img_response, response(img_status, img_body));
        }
        // a response with no status is handed on as it is
        let fake = FakeTransport::new(|_| Ok(Response::default()));
        let diagram = Mermaid::with_server(GRAPH, DEFAULT_SERVER, &fake).unwrap();
        assert_eq!(diagram.svg_response.status_code, None);
        assert_eq!(diagram.img_response, Response::default());
    }

    #[test]
    fn get_error_comes_out_unchanged() {
        // svg fails: one GET, no img GET
        let fake = FakeTransport::new(|_| Err(RequestError::Connection("offline".to_string())));
        let err = Mermaid::with_server(GRAPH, DEFAULT_SERVER, &fake).unwrap_err();
        assert!(matches!(err, RequestError::Connection(ref m) if m == "offline"));
        assert_eq!(
            fake.urls(),
            vec![format!("https://mermaid.ink/svg/{GRAPH_B64}")]
        );

        // img fails: two GETs, the error comes out, the svg answer is dropped
        let fake = FakeTransport::new(|n| {
            if n == 0 {
                Ok(response(200, "<svg></svg>"))
            } else {
                Err(RequestError::Connection("offline".to_string()))
            }
        });
        let err = Mermaid::with_server(GRAPH, DEFAULT_SERVER, &fake).unwrap_err();
        assert!(matches!(err, RequestError::Connection(ref m) if m == "offline"));
        assert_eq!(fake.urls().len(), 2);

        // other kinds and an empty message are not changed either
        let fake = FakeTransport::new(|_| {
            Err(RequestError::Other {
                class: "Timeout".to_string(),
                message: "timed out".to_string(),
            })
        });
        let err = Mermaid::with_server(GRAPH, DEFAULT_SERVER, &fake).unwrap_err();
        assert!(matches!(err, RequestError::Other { ref class, ref message }
            if class == "Timeout" && message == "timed out"));
        let fake = FakeTransport::new(|_| Err(RequestError::Connection(String::new())));
        let err = Mermaid::with_server(GRAPH, DEFAULT_SERVER, &fake).unwrap_err();
        assert!(matches!(err, RequestError::Connection(ref m) if m.is_empty()));
        assert_eq!(fake.urls().len(), 1);
    }

    #[test]
    fn server_address_reads_the_environment_at_each_call() {
        let _env = crate::py::env::isolate();

        crate::py::env::remove("MERMAID_INK_SERVER");
        assert_eq!(server_address(), "https://mermaid.ink");
        let fake = FakeTransport::ok();
        Mermaid::new(GRAPH, &fake).unwrap();
        assert_eq!(
            fake.urls(),
            vec![
                format!("https://mermaid.ink/svg/{GRAPH_B64}"),
                format!("https://mermaid.ink/img/{GRAPH_B64}")
            ]
        );

        crate::py::env::set("MERMAID_INK_SERVER", "http://127.0.0.1:3000/");
        assert_eq!(server_address(), "http://127.0.0.1:3000/");
        let fake = FakeTransport::ok();
        Mermaid::new(GRAPH, &fake).unwrap();
        assert_eq!(
            fake.urls(),
            vec![
                format!("http://127.0.0.1:3000//svg/{GRAPH_B64}"),
                format!("http://127.0.0.1:3000//img/{GRAPH_B64}"),
            ]
        );

        crate::py::env::set("MERMAID_INK_SERVER", "");
        assert_eq!(server_address(), "");
        let fake = FakeTransport::ok();
        Mermaid::new(GRAPH, &fake).unwrap();
        assert_eq!(
            fake.urls(),
            vec![format!("/svg/{GRAPH_B64}"), format!("/img/{GRAPH_B64}")]
        );

        crate::py::env::remove("MERMAID_INK_SERVER");
        assert_eq!(server_address(), DEFAULT_SERVER);
        let fake = FakeTransport::ok();
        Mermaid::new(GRAPH, &fake).unwrap();
        assert_eq!(
            fake.urls(),
            vec![
                format!("https://mermaid.ink/svg/{GRAPH_B64}"),
                format!("https://mermaid.ink/img/{GRAPH_B64}")
            ]
        );
    }
}
