//! Probe tests of the facade `codewiki::deps::mermaid` (the Python library `mermaid-py` 0.8.0).
//!
//! One test per probe recorded on the Python package `mermaid-py`. `01_urls.py` and `02_answers.py` replace
//! `requests.get` with a fake: here a fake `requests::Transport` is handed to `Mermaid::new`.
//! `03_local_server.py` uses the real `requests` against a server of the probe on 127.0.0.1: here the real
//! `ReqwestTransport` (without proxies, as the probe deletes the proxy variables) against a listener of
//! this file on 127.0.0.1. No test reaches mermaid.ink.
//!
//! Each test prints its cases as the probe prints them (`name json.dumps(value, sort_keys=True)`) and
//! compares the lines with the recorded stdout. What the facade has no counterpart for is left out of the
//! recorded lines (`project_*`, each says why).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codewiki::deps::mermaid::Mermaid;
use codewiki::deps::requests::{RequestError, ReqwestTransport, Response, Transport};
use codewiki::py::exceptions::PyException;
use codewiki::py::json::{dumps, loads, DumpOptions};
use serde_json::{json, Value};

/// `print(name, json.dumps(value, sort_keys=True, ensure_ascii=True))`.
fn line(name: &str, value: &Value) -> String {
    format!("{name} {}", dumps(value, &DumpOptions::default().sorted()))
}

/// Compares the printed lines with the recorded ones, by position.
fn compare(probe: &str, expected: &[String], printed: &[String]) {
    let mut failures = Vec::new();
    if expected.len() != printed.len() {
        failures.push(format!(
            "{} lines recorded, {} printed",
            expected.len(),
            printed.len()
        ));
    }
    for (i, want) in expected.iter().enumerate() {
        let got = printed.get(i).map(String::as_str).unwrap_or("<none>");
        if want != got {
            failures.push(format!(
                "line {}\n  expected: {want}\n  actual:   {got}",
                i + 1
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{probe}: {} difference(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// A recorded line: its name and its JSON value.
fn split(recorded: &str) -> (String, Value) {
    let (name, rest) = recorded.split_once(' ').unwrap_or((recorded, "null"));
    (
        name.to_string(),
        loads(rest).unwrap_or_else(|e| panic!("not JSON ({e:?}): {recorded}")),
    )
}

// =====================================================================================================
// 01_urls.py

const RECORDED_01: &str = r###"module {"all": ["Config", "Direction", "Graph", "Icon", "Mermaid", "Position", "Style", "load", "text_to_snake_case"], "getattr_MermaidError": "()", "has_MermaidError": false, "version": "0.8.0"}
default_server {"_diagram": "Zmxvd2NoYXJ0IFRECkEtLT5C", "calls": [{"args": ["https://mermaid.ink/svg/Zmxvd2NoYXJ0IFRECkEtLT5C"], "kwargs": []}, {"args": ["https://mermaid.ink/img/Zmxvd2NoYXJ0IFRECkEtLT5C"], "kwargs": []}], "script": "flowchart TD\nA-->B", "svg_is_img": false}
invalid_fixture {"_diagram": "Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ==", "calls": [{"args": ["https://mermaid.ink/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="], "kwargs": []}, {"args": ["https://mermaid.ink/img/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="], "kwargs": []}], "script": "flowchart TD\nC{msg.error()?}", "svg_is_img": false}
fixed_fixture {"_diagram": "Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9", "calls": [{"args": ["https://mermaid.ink/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"], "kwargs": []}, {"args": ["https://mermaid.ink/img/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"], "kwargs": []}], "script": "flowchart TD\nC{\"msg.error()?\"}", "svg_is_img": false}
pad_0 {"_diagram": "YWJj", "calls": [{"args": ["https://mermaid.ink/svg/YWJj"], "kwargs": []}, {"args": ["https://mermaid.ink/img/YWJj"], "kwargs": []}], "script": "abc", "svg_is_img": false}
pad_1 {"_diagram": "YWI=", "calls": [{"args": ["https://mermaid.ink/svg/YWI="], "kwargs": []}, {"args": ["https://mermaid.ink/img/YWI="], "kwargs": []}], "script": "ab", "svg_is_img": false}
pad_2 {"_diagram": "YQ==", "calls": [{"args": ["https://mermaid.ink/svg/YQ=="], "kwargs": []}, {"args": ["https://mermaid.ink/img/YQ=="], "kwargs": []}], "script": "a", "svg_is_img": false}
empty {"_diagram": "", "calls": [{"args": ["https://mermaid.ink/svg/"], "kwargs": []}, {"args": ["https://mermaid.ink/img/"], "kwargs": []}], "script": "", "svg_is_img": false}
urlsafe_minus {"_diagram": "w7vDr8K-", "calls": [{"args": ["https://mermaid.ink/svg/w7vDr8K-"], "kwargs": []}, {"args": ["https://mermaid.ink/img/w7vDr8K-"], "kwargs": []}], "script": "\u00fb\u00ef\u00be", "svg_is_img": false}
urlsafe_underscore {"_diagram": "Pz8_fn5-", "calls": [{"args": ["https://mermaid.ink/svg/Pz8_fn5-"], "kwargs": []}, {"args": ["https://mermaid.ink/img/Pz8_fn5-"], "kwargs": []}], "script": "???~~~", "svg_is_img": false}
unicode {"_diagram": "Z3JhcGggTFIKICBBWyJuxZN1ZCDCq8OpwrsiXSAtLT4gQlvml6XmnKzoqp4g8J-agF0=", "calls": [{"args": ["https://mermaid.ink/svg/Z3JhcGggTFIKICBBWyJuxZN1ZCDCq8OpwrsiXSAtLT4gQlvml6XmnKzoqp4g8J-agF0="], "kwargs": []}, {"args": ["https://mermaid.ink/img/Z3JhcGggTFIKICBBWyJuxZN1ZCDCq8OpwrsiXSAtLT4gQlvml6XmnKzoqp4g8J-agF0="], "kwargs": []}], "script": "graph LR\n  A[\"n\u0153ud \u00ab\u00e9\u00bb\"] --> B[\u65e5\u672c\u8a9e \ud83d\ude80]", "svg_is_img": false}
crlf_and_tabs {"_diagram": "Z3JhcGggVEQNCglBIC0tPiBCDQo=", "calls": [{"args": ["https://mermaid.ink/svg/Z3JhcGggVEQNCglBIC0tPiBCDQo="], "kwargs": []}, {"args": ["https://mermaid.ink/img/Z3JhcGggVEQNCglBIC0tPiBCDQo="], "kwargs": []}], "script": "graph TD\r\n\tA --> B\r\n", "svg_is_img": false}
leading_trailing_space {"_diagram": "ICAKIGdyYXBoIFRECiAgQS0tPkIgCgo=", "calls": [{"args": ["https://mermaid.ink/svg/ICAKIGdyYXBoIFRECiAgQS0tPkIgCgo="], "kwargs": []}, {"args": ["https://mermaid.ink/img/ICAKIGdyYXBoIFRECiAgQS0tPkIgCgo="], "kwargs": []}], "script": "  \n graph TD\n  A-->B \n\n", "svg_is_img": false}
front_matter {"_diagram": "LS0tCnRpdGxlOiBUCi0tLQpzZXF1ZW5jZURpYWdyYW0KICBBbGljZS0-PkJvYjogSGk_IGE9YiZjPWQgI3g=", "calls": [{"args": ["https://mermaid.ink/svg/LS0tCnRpdGxlOiBUCi0tLQpzZXF1ZW5jZURpYWdyYW0KICBBbGljZS0-PkJvYjogSGk_IGE9YiZjPWQgI3g="], "kwargs": []}, {"args": ["https://mermaid.ink/img/LS0tCnRpdGxlOiBUCi0tLQpzZXF1ZW5jZURpYWdyYW0KICBBbGljZS0-PkJvYjogSGk_IGE9YiZjPWQgI3g="], "kwargs": []}], "script": "---\ntitle: T\n---\nsequenceDiagram\n  Alice->>Bob: Hi? a=b&c=d #x", "svg_is_img": false}
long {"_diagram": "Zmxvd2NoYXJ0IFRECiAgTjBbTm9kZSBudW1iZXIgMF0gLS0-IE4xCiAgTjFbTm9kZSBudW1iZXIgMV0gLS0-IE4yCiAgTjJbTm9kZSBudW1iZXIgMl0gLS0-IE4zCiAgTjNbTm9kZSBudW1iZXIgM10gLS0-IE40CiAgTjRbTm9kZSBudW1iZXIgNF0gLS0-IE41CiAgTjVbTm9kZSBudW1iZXIgNV0gLS0-IE42CiAgTjZbTm9kZSBudW1iZXIgNl0gLS0-IE43CiAgTjdbTm9kZSBudW1iZXIgN10gLS0-IE44CiAgTjhbTm9kZSBudW1iZXIgOF0gLS0-IE45CiAgTjlbTm9kZSBudW1iZXIgOV0gLS0-IE4xMAogIE4xMFtOb2RlIG51bWJlciAxMF0gLS0-IE4xMQogIE4xMVtOb2RlIG51bWJlciAxMV0gLS0-IE4xMgogIE4xMltOb2RlIG51bWJlciAxMl0gLS0-IE4xMwogIE4xM1tOb2RlIG51bWJlciAxM10gLS0-IE4xNAogIE4xNFtOb2RlIG51bWJlciAxNF0gLS0-IE4xNQogIE4xNVtOb2RlIG51bWJlciAxNV0gLS0-IE4xNgogIE4xNltOb2RlIG51bWJlciAxNl0gLS0-IE4xNwogIE4xN1tOb2RlIG51bWJlciAxN10gLS0-IE4xOAogIE4xOFtOb2RlIG51bWJlciAxOF0gLS0-IE4xOQogIE4xOVtOb2RlIG51bWJlciAxOV0gLS0-IE4yMAogIE4yMFtOb2RlIG51bWJlciAyMF0gLS0-IE4yMQogIE4yMVtOb2RlIG51bWJlciAyMV0gLS0-IE4yMgogIE4yMltOb2RlIG51bWJlciAyMl0gLS0-IE4yMwogIE4yM1tOb2RlIG51bWJlciAyM10gLS0-IE4yNAogIE4yNFtOb2RlIG51bWJlciAyNF0gLS0-IE4yNQogIE4yNVtOb2RlIG51bWJlciAyNV0gLS0-IE4yNgogIE4yNltOb2RlIG51bWJlciAyNl0gLS0-IE4yNwogIE4yN1tOb2RlIG51bWJlciAyN10gLS0-IE4yOAogIE4yOFtOb2RlIG51bWJlciAyOF0gLS0-IE4yOQogIE4yOVtOb2RlIG51bWJlciAyOV0gLS0-IE4zMAogIE4zMFtOb2RlIG51bWJlciAzMF0gLS0-IE4zMQogIE4zMVtOb2RlIG51bWJlciAzMV0gLS0-IE4zMgogIE4zMltOb2RlIG51bWJlciAzMl0gLS0-IE4zMwogIE4zM1tOb2RlIG51bWJlciAzM10gLS0-IE4zNAogIE4zNFtOb2RlIG51bWJlciAzNF0gLS0-IE4zNQogIE4zNVtOb2RlIG51bWJlciAzNV0gLS0-IE4zNgogIE4zNltOb2RlIG51bWJlciAzNl0gLS0-IE4zNwogIE4zN1tOb2RlIG51bWJlciAzN10gLS0-IE4zOAogIE4zOFtOb2RlIG51bWJlciAzOF0gLS0-IE4zOQogIE4zOVtOb2RlIG51bWJlciAzOV0gLS0-IE40MA==", "calls": [{"args": ["https://mermaid.ink/svg/Zmxvd2NoYXJ0IFRECiAgTjBbTm9kZSBudW1iZXIgMF0gLS0-IE4xCiAgTjFbTm9kZSBudW1iZXIgMV0gLS0-IE4yCiAgTjJbTm9kZSBudW1iZXIgMl0gLS0-IE4zCiAgTjNbTm9kZSBudW1iZXIgM10gLS0-IE40CiAgTjRbTm9kZSBudW1iZXIgNF0gLS0-IE41CiAgTjVbTm9kZSBudW1iZXIgNV0gLS0-IE42CiAgTjZbTm9kZSBudW1iZXIgNl0gLS0-IE43CiAgTjdbTm9kZSBudW1iZXIgN10gLS0-IE44CiAgTjhbTm9kZSBudW1iZXIgOF0gLS0-IE45CiAgTjlbTm9kZSBudW1iZXIgOV0gLS0-IE4xMAogIE4xMFtOb2RlIG51bWJlciAxMF0gLS0-IE4xMQogIE4xMVtOb2RlIG51bWJlciAxMV0gLS0-IE4xMgogIE4xMltOb2RlIG51bWJlciAxMl0gLS0-IE4xMwogIE4xM1tOb2RlIG51bWJlciAxM10gLS0-IE4xNAogIE4xNFtOb2RlIG51bWJlciAxNF0gLS0-IE4xNQogIE4xNVtOb2RlIG51bWJlciAxNV0gLS0-IE4xNgogIE4xNltOb2RlIG51bWJlciAxNl0gLS0-IE4xNwogIE4xN1tOb2RlIG51bWJlciAxN10gLS0-IE4xOAogIE4xOFtOb2RlIG51bWJlciAxOF0gLS0-IE4xOQogIE4xOVtOb2RlIG51bWJlciAxOV0gLS0-IE4yMAogIE4yMFtOb2RlIG51bWJlciAyMF0gLS0-IE4yMQogIE4yMVtOb2RlIG51bWJlciAyMV0gLS0-IE4yMgogIE4yMltOb2RlIG51bWJlciAyMl0gLS0-IE4yMwogIE4yM1tOb2RlIG51bWJlciAyM10gLS0-IE4yNAogIE4yNFtOb2RlIG51bWJlciAyNF0gLS0-IE4yNQogIE4yNVtOb2RlIG51bWJlciAyNV0gLS0-IE4yNgogIE4yNltOb2RlIG51bWJlciAyNl0gLS0-IE4yNwogIE4yN1tOb2RlIG51bWJlciAyN10gLS0-IE4yOAogIE4yOFtOb2RlIG51bWJlciAyOF0gLS0-IE4yOQogIE4yOVtOb2RlIG51bWJlciAyOV0gLS0-IE4zMAogIE4zMFtOb2RlIG51bWJlciAzMF0gLS0-IE4zMQogIE4zMVtOb2RlIG51bWJlciAzMV0gLS0-IE4zMgogIE4zMltOb2RlIG51bWJlciAzMl0gLS0-IE4zMwogIE4zM1tOb2RlIG51bWJlciAzM10gLS0-IE4zNAogIE4zNFtOb2RlIG51bWJlciAzNF0gLS0-IE4zNQogIE4zNVtOb2RlIG51bWJlciAzNV0gLS0-IE4zNgogIE4zNltOb2RlIG51bWJlciAzNl0gLS0-IE4zNwogIE4zN1tOb2RlIG51bWJlciAzN10gLS0-IE4zOAogIE4zOFtOb2RlIG51bWJlciAzOF0gLS0-IE4zOQogIE4zOVtOb2RlIG51bWJlciAzOV0gLS0-IE40MA=="], "kwargs": []}, {"args": ["https://mermaid.ink/img/Zmxvd2NoYXJ0IFRECiAgTjBbTm9kZSBudW1iZXIgMF0gLS0-IE4xCiAgTjFbTm9kZSBudW1iZXIgMV0gLS0-IE4yCiAgTjJbTm9kZSBudW1iZXIgMl0gLS0-IE4zCiAgTjNbTm9kZSBudW1iZXIgM10gLS0-IE40CiAgTjRbTm9kZSBudW1iZXIgNF0gLS0-IE41CiAgTjVbTm9kZSBudW1iZXIgNV0gLS0-IE42CiAgTjZbTm9kZSBudW1iZXIgNl0gLS0-IE43CiAgTjdbTm9kZSBudW1iZXIgN10gLS0-IE44CiAgTjhbTm9kZSBudW1iZXIgOF0gLS0-IE45CiAgTjlbTm9kZSBudW1iZXIgOV0gLS0-IE4xMAogIE4xMFtOb2RlIG51bWJlciAxMF0gLS0-IE4xMQogIE4xMVtOb2RlIG51bWJlciAxMV0gLS0-IE4xMgogIE4xMltOb2RlIG51bWJlciAxMl0gLS0-IE4xMwogIE4xM1tOb2RlIG51bWJlciAxM10gLS0-IE4xNAogIE4xNFtOb2RlIG51bWJlciAxNF0gLS0-IE4xNQogIE4xNVtOb2RlIG51bWJlciAxNV0gLS0-IE4xNgogIE4xNltOb2RlIG51bWJlciAxNl0gLS0-IE4xNwogIE4xN1tOb2RlIG51bWJlciAxN10gLS0-IE4xOAogIE4xOFtOb2RlIG51bWJlciAxOF0gLS0-IE4xOQogIE4xOVtOb2RlIG51bWJlciAxOV0gLS0-IE4yMAogIE4yMFtOb2RlIG51bWJlciAyMF0gLS0-IE4yMQogIE4yMVtOb2RlIG51bWJlciAyMV0gLS0-IE4yMgogIE4yMltOb2RlIG51bWJlciAyMl0gLS0-IE4yMwogIE4yM1tOb2RlIG51bWJlciAyM10gLS0-IE4yNAogIE4yNFtOb2RlIG51bWJlciAyNF0gLS0-IE4yNQogIE4yNVtOb2RlIG51bWJlciAyNV0gLS0-IE4yNgogIE4yNltOb2RlIG51bWJlciAyNl0gLS0-IE4yNwogIE4yN1tOb2RlIG51bWJlciAyN10gLS0-IE4yOAogIE4yOFtOb2RlIG51bWJlciAyOF0gLS0-IE4yOQogIE4yOVtOb2RlIG51bWJlciAyOV0gLS0-IE4zMAogIE4zMFtOb2RlIG51bWJlciAzMF0gLS0-IE4zMQogIE4zMVtOb2RlIG51bWJlciAzMV0gLS0-IE4zMgogIE4zMltOb2RlIG51bWJlciAzMl0gLS0-IE4zMwogIE4zM1tOb2RlIG51bWJlciAzM10gLS0-IE4zNAogIE4zNFtOb2RlIG51bWJlciAzNF0gLS0-IE4zNQogIE4zNVtOb2RlIG51bWJlciAzNV0gLS0-IE4zNgogIE4zNltOb2RlIG51bWJlciAzNl0gLS0-IE4zNwogIE4zN1tOb2RlIG51bWJlciAzN10gLS0-IE4zOAogIE4zOFtOb2RlIG51bWJlciAzOF0gLS0-IE4zOQogIE4zOVtOb2RlIG51bWJlciAzOV0gLS0-IE40MA=="], "kwargs": []}], "script": "flowchart TD\n  N0[Node number 0] --> N1\n  N1[Node number 1] --> N2\n  N2[Node number 2] --> N3\n  N3[Node number 3] --> N4\n  N4[Node number 4] --> N5\n  N5[Node number 5] --> N6\n  N6[Node number 6] --> N7\n  N7[Node number 7] --> N8\n  N8[Node number 8] --> N9\n  N9[Node number 9] --> N10\n  N10[Node number 10] --> N11\n  N11[Node number 11] --> N12\n  N12[Node number 12] --> N13\n  N13[Node number 13] --> N14\n  N14[Node number 14] --> N15\n  N15[Node number 15] --> N16\n  N16[Node number 16] --> N17\n  N17[Node number 17] --> N18\n  N18[Node number 18] --> N19\n  N19[Node number 19] --> N20\n  N20[Node number 20] --> N21\n  N21[Node number 21] --> N22\n  N22[Node number 22] --> N23\n  N23[Node number 23] --> N24\n  N24[Node number 24] --> N25\n  N25[Node number 25] --> N26\n  N26[Node number 26] --> N27\n  N27[Node number 27] --> N28\n  N28[Node number 28] --> N29\n  N29[Node number 29] --> N30\n  N30[Node number 30] --> N31\n  N31[Node number 31] --> N32\n  N32[Node number 32] --> N33\n  N33[Node number 33] --> N34\n  N34[Node number 34] --> N35\n  N35[Node number 35] --> N36\n  N36[Node number 36] --> N37\n  N37[Node number 37] --> N38\n  N38[Node number 38] --> N39\n  N39[Node number 39] --> N40", "svg_is_img": false}
server_local {"_diagram": "Z3JhcGggVEQKQS0tPkI=", "calls": [{"args": ["http://127.0.0.1:3000/svg/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}, {"args": ["http://127.0.0.1:3000/img/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}], "script": "graph TD\nA-->B", "svg_is_img": false}
server_trailing_slash {"_diagram": "Z3JhcGggVEQKQS0tPkI=", "calls": [{"args": ["http://127.0.0.1:3000//svg/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}, {"args": ["http://127.0.0.1:3000//img/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}], "script": "graph TD\nA-->B", "svg_is_img": false}
server_with_path {"_diagram": "Z3JhcGggVEQKQS0tPkI=", "calls": [{"args": ["https://ink.example.org/mermaid/svg/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}, {"args": ["https://ink.example.org/mermaid/img/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}], "script": "graph TD\nA-->B", "svg_is_img": false}
server_no_scheme {"_diagram": "Z3JhcGggVEQKQS0tPkI=", "calls": [{"args": ["ink.example.org/svg/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}, {"args": ["ink.example.org/img/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}], "script": "graph TD\nA-->B", "svg_is_img": false}
server_empty {"_diagram": "Z3JhcGggVEQKQS0tPkI=", "calls": [{"args": ["/svg/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}, {"args": ["/img/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}], "script": "graph TD\nA-->B", "svg_is_img": false}
server_spaces {"_diagram": "Z3JhcGggVEQKQS0tPkI=", "calls": [{"args": ["  http://127.0.0.1:3000  /svg/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}, {"args": ["  http://127.0.0.1:3000  /img/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}], "script": "graph TD\nA-->B", "svg_is_img": false}
server_unset_again {"_diagram": "Z3JhcGggVEQKQS0tPkI=", "calls": [{"args": ["https://mermaid.ink/svg/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}, {"args": ["https://mermaid.ink/img/Z3JhcGggVEQKQS0tPkI="], "kwargs": []}], "script": "graph TD\nA-->B", "svg_is_img": false}
"###;

/// The probe's `fake_get`: records the URL, answers 200 `<svg></svg>`.
struct Recorder {
    calls: Mutex<Vec<String>>,
}

impl Transport for Recorder {
    fn get(&self, url: &str) -> Result<Response, RequestError> {
        self.calls.lock().unwrap().push(url.to_string());
        Ok(Response {
            status_code: Some(200),
            content: Some(b"<svg></svg>".to_vec()),
            encoding: None,
        })
    }
}

/// What the facade has no counterpart for:
/// - the line `module` (the Python module's `__version__`, `__all__` and the missing `MermaidError`: the
///   facade has `Mermaid` and `DEFAULT_SERVER` only, and no type stands for MermaidError, its contract);
/// - `svg_is_img` (whether the two answers are one Python object: two Rust values are never one);
/// `_diagram` (private in Python) is read here off the first URL, the text after its last `/svg/`.
fn project_01(recorded: &str) -> Vec<String> {
    recorded
        .lines()
        .filter(|l| !l.starts_with("module "))
        .map(|l| {
            let (name, mut v) = split(l);
            if let Value::Object(m) = &mut v {
                m.remove("svg_is_img");
            }
            line(&name, &v)
        })
        .collect()
}

#[test]
fn urls_01() {
    let _env = codewiki::py::env::isolate();
    codewiki::py::env::remove("MERMAID_INK_SERVER");
    let fake = Recorder {
        calls: Mutex::new(Vec::new()),
    };
    let mut printed = Vec::new();
    let mut urls = |label: &str, script: &str| {
        fake.calls.lock().unwrap().clear();
        let result = Mermaid::new(script, &fake);
        let calls = fake.calls.lock().unwrap().clone();
        let diagram = calls
            .first()
            .and_then(|u| u.rsplit_once("/svg/"))
            .map(|(_, b)| b.to_string());
        let mut out = json!({
            "script": script,
            "calls": calls.iter().map(|u| json!({"args": [u], "kwargs": []})).collect::<Vec<_>>(),
            "_diagram": diagram,
        });
        if let Err(e) = result {
            out["error"] = json!(e.to_string());
        }
        printed.push(line(label, &out));
    };
    urls("default_server", "flowchart TD\nA-->B");
    let long: String = format!(
        "flowchart TD\n{}",
        (0..40)
            .map(|i| format!("  N{i}[Node number {i}] --> N{}", i + 1))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let scripts: Vec<(&str, String)> = vec![
        ("invalid_fixture", "flowchart TD\nC{msg.error()?}".into()),
        ("fixed_fixture", "flowchart TD\nC{\"msg.error()?\"}".into()),
        ("pad_0", "abc".into()),
        ("pad_1", "ab".into()),
        ("pad_2", "a".into()),
        ("empty", "".into()),
        ("urlsafe_minus", "\u{fb}\u{ef}\u{be}".into()),
        ("urlsafe_underscore", "???~~~".into()),
        ("unicode", "graph LR\n  A[\"n\u{153}ud \u{ab}\u{e9}\u{bb}\"] --> B[\u{65e5}\u{672c}\u{8a9e} \u{1f680}]".into()),
        ("crlf_and_tabs", "graph TD\r\n\tA --> B\r\n".into()),
        ("leading_trailing_space", "  \n graph TD\n  A-->B \n\n".into()),
        ("front_matter", "---\ntitle: T\n---\nsequenceDiagram\n  Alice->>Bob: Hi? a=b&c=d #x".into()),
        ("long", long),
    ];
    for (label, script) in &scripts {
        urls(label, script);
    }
    for (label, server) in [
        ("server_local", "http://127.0.0.1:3000"),
        ("server_trailing_slash", "http://127.0.0.1:3000/"),
        ("server_with_path", "https://ink.example.org/mermaid"),
        ("server_no_scheme", "ink.example.org"),
        ("server_empty", ""),
        ("server_spaces", "  http://127.0.0.1:3000  "),
    ] {
        codewiki::py::env::set("MERMAID_INK_SERVER", server);
        urls(label, "graph TD\nA-->B");
    }
    codewiki::py::env::remove("MERMAID_INK_SERVER");
    urls("server_unset_again", "graph TD\nA-->B");
    compare("01_urls", &project_01(RECORDED_01), &printed);
}

// =====================================================================================================
// 02_answers.py

const RECORDED_02: &str = r###"both_200 {"gets": ["svg", "img"], "img_response": {"status_code": 200, "status_is_int": true, "text": "<svg></svg>"}, "svg_response": {"status_code": 200, "status_is_int": true, "text": "<svg></svg>"}}
both_400_parse_error {"gets": ["svg", "img"], "img_response": {"status_code": 400, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}, "svg_response": {"status_code": 400, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}}
both_422_parse_error {"gets": ["svg", "img"], "img_response": {"status_code": 422, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}, "svg_response": {"status_code": 422, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}}
both_503_parse_error {"gets": ["svg", "img"], "img_response": {"status_code": 503, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}, "svg_response": {"status_code": 503, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}}
both_429 {"gets": ["svg", "img"], "img_response": {"status_code": 429, "status_is_int": true, "text": "Too many requests"}, "svg_response": {"status_code": 429, "status_is_int": true, "text": "Too many requests"}}
both_400_bad_parameters {"gets": ["svg", "img"], "img_response": {"status_code": 400, "status_is_int": true, "text": "Bad parameters"}, "svg_response": {"status_code": 400, "status_is_int": true, "text": "Bad parameters"}}
both_404 {"gets": ["svg", "img"], "img_response": {"status_code": 404, "status_is_int": true, "text": "Not Found"}, "svg_response": {"status_code": 404, "status_is_int": true, "text": "Not Found"}}
both_500_empty {"gets": ["svg", "img"], "img_response": {"status_code": 500, "status_is_int": true, "text": ""}, "svg_response": {"status_code": 500, "status_is_int": true, "text": ""}}
both_204_empty {"gets": ["svg", "img"], "img_response": {"status_code": 204, "status_is_int": true, "text": ""}, "svg_response": {"status_code": 204, "status_is_int": true, "text": ""}}
svg_200_img_400 {"gets": ["svg", "img"], "img_response": {"status_code": 400, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}, "svg_response": {"status_code": 200, "status_is_int": true, "text": "<svg></svg>"}}
svg_400_img_200 {"gets": ["svg", "img"], "img_response": {"status_code": 200, "status_is_int": true, "text": "JFIF"}, "svg_response": {"status_code": 400, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}}
svg_503_img_400 {"gets": ["svg", "img"], "img_response": {"status_code": 400, "status_is_int": true, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}, "svg_response": {"status_code": 503, "status_is_int": true, "text": "Service Unavailable"}}
svg_200_img_503 {"gets": ["svg", "img"], "img_response": {"status_code": 503, "status_is_int": true, "text": "Service Unavailable"}, "svg_response": {"status_code": 200, "status_is_int": true, "text": "<svg></svg>"}}
long_body {"gets": ["svg", "img"], "img_response": {"status_code": 400, "status_is_int": true, "text": "Parse error on line 2: expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, got 'PS'"}, "svg_response": {"status_code": 400, "status_is_int": true, "text": "Parse error on line 2: expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, expected token, got 'PS'"}}
body_utf8 {"gets": ["svg", "img"], "img_response": {"status_code": 400, "status_is_int": true, "text": "Parse error: n\u0153ud \u00ab\u00e9\u00bb \u2192 \u65e5\u672c\u8a9e"}, "svg_response": {"status_code": 400, "status_is_int": true, "text": "Parse error: n\u0153ud \u00ab\u00e9\u00bb \u2192 \u65e5\u672c\u8a9e"}}
svg_raises_connection_error {"gets": ["svg"], "raised": {"is_MermaidError": false, "status_code": "None", "str": "offline", "type": "ConnectionError"}}
img_raises_connection_error {"gets": ["svg", "img"], "raised": {"is_MermaidError": false, "status_code": "None", "str": "offline", "type": "ConnectionError"}}
svg_raises_timeout {"gets": ["svg"], "raised": {"is_MermaidError": false, "status_code": "None", "str": "timed out", "type": "Timeout"}}
svg_raises_other {"gets": ["svg"], "raised": {"is_MermaidError": false, "status_code": "None", "str": "boom", "type": "RuntimeError"}}
svg_raises_empty_message {"gets": ["svg"], "raised": {"is_MermaidError": false, "status_code": "None", "str": "", "type": "ConnectionError"}}
"###;

const PARSE_ERROR: &str = "Parse error on line 2: expected DIAMOND_STOP, got 'PS'";
const INVALID: &str = "flowchart TD\nC{msg.error()?}";
const FIXED: &str = "flowchart TD\nC{\"msg.error()?\"}";

/// What the probe's fake gives: an answer, or an exception it raises.
#[derive(Clone)]
enum Answer {
    Body(u16, Vec<u8>),
    Raise(RequestError),
}

/// The probe's `fake_get`: notes the kind of the URL (`svg` / `img`), gives the answers in order, the
/// last one again and again.
struct Scripted {
    todo: Mutex<Vec<Answer>>,
    seen: Mutex<Vec<String>>,
}

impl Transport for Scripted {
    fn get(&self, url: &str) -> Result<Response, RequestError> {
        self.seen
            .lock()
            .unwrap()
            .push(url.split('/').nth(3).unwrap_or("").to_string());
        let mut todo = self.todo.lock().unwrap();
        let item = if todo.len() > 1 {
            todo.remove(0)
        } else {
            todo[0].clone()
        };
        match item {
            // a hand-made `requests.Response()`: status and `_content` set, no encoding
            Answer::Body(code, body) => Ok(Response {
                status_code: Some(code),
                content: Some(body),
                encoding: None,
            }),
            Answer::Raise(e) => Err(e),
        }
    }
}

/// `is_MermaidError` and `status_code` of a raised exception: 0.8.0 has no MermaidError and a requests
/// exception no status (both always false / "None" in the recording); the facade has no type for
/// MermaidError and `RequestError` no status (its contract). Left out.
fn project_02(recorded: &str) -> Vec<String> {
    recorded
        .lines()
        .map(|l| {
            let (name, mut v) = split(l);
            if let Some(Value::Object(r)) = v.get_mut("raised") {
                r.remove("is_MermaidError");
                r.remove("status_code");
            }
            line(&name, &v)
        })
        .collect()
}

fn run_02(printed: &mut Vec<String>, label: &str, script: &str, answers: Vec<Answer>) {
    let fake = Scripted {
        todo: Mutex::new(answers),
        seen: Mutex::new(Vec::new()),
    };
    let result = Mermaid::new(script, &fake);
    let mut out = json!({"gets": fake.seen.lock().unwrap().clone()});
    match result {
        Err(e) => out["raised"] = json!({"type": e.class_name(), "str": e.to_string()}),
        Ok(diagram) => {
            for (name, r) in [
                ("svg_response", &diagram.svg_response),
                ("img_response", &diagram.img_response),
            ] {
                out[name] = json!({"status_code": r.status_code, "status_is_int": r.status_code.is_some(), "text": r.text()});
            }
        }
    }
    printed.push(line(label, &out));
}

#[test]
fn answers_02() {
    let _env = codewiki::py::env::isolate();
    codewiki::py::env::remove("MERMAID_INK_SERVER");
    let mut printed = Vec::new();
    let pe = PARSE_ERROR.as_bytes().to_vec();
    for (label, code, body) in [
        ("both_200", 200, b"<svg></svg>".to_vec()),
        ("both_400_parse_error", 400, pe.clone()),
        ("both_422_parse_error", 422, pe.clone()),
        ("both_503_parse_error", 503, pe.clone()),
        ("both_429", 429, b"Too many requests".to_vec()),
        ("both_400_bad_parameters", 400, b"Bad parameters".to_vec()),
        ("both_404", 404, b"Not Found".to_vec()),
        ("both_500_empty", 500, Vec::new()),
        ("both_204_empty", 204, Vec::new()),
    ] {
        run_02(&mut printed, label, INVALID, vec![Answer::Body(code, body)]);
    }
    let svg = || Answer::Body(200, b"<svg></svg>".to_vec());
    let parse = |code| Answer::Body(code, PARSE_ERROR.as_bytes().to_vec());
    run_02(
        &mut printed,
        "svg_200_img_400",
        INVALID,
        vec![svg(), parse(400)],
    );
    run_02(
        &mut printed,
        "svg_400_img_200",
        INVALID,
        vec![parse(400), Answer::Body(200, b"JFIF".to_vec())],
    );
    run_02(
        &mut printed,
        "svg_503_img_400",
        INVALID,
        vec![
            Answer::Body(503, b"Service Unavailable".to_vec()),
            parse(400),
        ],
    );
    run_02(
        &mut printed,
        "svg_200_img_503",
        FIXED,
        vec![svg(), Answer::Body(503, b"Service Unavailable".to_vec())],
    );
    let long = format!(
        "Parse error on line 2: {}got 'PS'",
        "expected token, ".repeat(50)
    );
    run_02(
        &mut printed,
        "long_body",
        INVALID,
        vec![Answer::Body(400, long.into_bytes())],
    );
    run_02(
        &mut printed,
        "body_utf8",
        INVALID,
        vec![Answer::Body(
            400,
            "Parse error: n\u{153}ud \u{ab}\u{e9}\u{bb} \u{2192} \u{65e5}\u{672c}\u{8a9e}"
                .as_bytes()
                .to_vec(),
        )],
    );
    let offline = || Answer::Raise(RequestError::Connection("offline".into()));
    run_02(
        &mut printed,
        "svg_raises_connection_error",
        FIXED,
        vec![offline()],
    );
    run_02(
        &mut printed,
        "img_raises_connection_error",
        FIXED,
        vec![svg(), offline()],
    );
    // requests.Timeout and a RuntimeError: classes `RequestError` has no own variant for (`Other`)
    run_02(
        &mut printed,
        "svg_raises_timeout",
        FIXED,
        vec![Answer::Raise(RequestError::Other {
            class: "Timeout".into(),
            message: "timed out".into(),
        })],
    );
    run_02(
        &mut printed,
        "svg_raises_other",
        FIXED,
        vec![Answer::Raise(RequestError::Other {
            class: "RuntimeError".into(),
            message: "boom".into(),
        })],
    );
    run_02(
        &mut printed,
        "svg_raises_empty_message",
        FIXED,
        vec![Answer::Raise(RequestError::Connection(String::new()))],
    );
    compare("02_answers", &project_02(RECORDED_02), &printed);
}

// =====================================================================================================
// 03_local_server.py

const RECORDED_03: &str = r###"ok {"img_response": {"status_code": 200, "text": "<11 bytes>"}, "server_saw": [["GET", "/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"], ["GET", "/img/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"]], "svg_response": {"status_code": 200, "text": "<svg></svg>"}}
ok_headers ["accept", "accept-encoding", "connection", "host", "user-agent"]
both_400 {"img_response": {"status_code": 400, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}, "server_saw": [["GET", "/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="], ["GET", "/img/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="]], "svg_response": {"status_code": 400, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}}
both_503 {"img_response": {"status_code": 503, "text": "<html>Service Unavailable</html>"}, "server_saw": [["GET", "/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="], ["GET", "/img/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="]], "svg_response": {"status_code": 503, "text": "<html>Service Unavailable</html>"}}
both_404 {"img_response": {"status_code": 404, "text": "Not Found"}, "server_saw": [["GET", "/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="], ["GET", "/img/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="]], "svg_response": {"status_code": 404, "text": "Not Found"}}
svg_200_img_400 {"img_response": {"status_code": 400, "text": "Parse error on line 2: expected DIAMOND_STOP, got 'PS'"}, "server_saw": [["GET", "/svg/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="], ["GET", "/img/Zmxvd2NoYXJ0IFRECkN7bXNnLmVycm9yKCk_fQ=="]], "svg_response": {"status_code": 200, "text": "<svg></svg>"}}
dropped_svg {"raised": {"bases": ["RequestException", "OSError", "Exception"], "is_MermaidError": false, "str": "('Connection aborted.', RemoteDisconnected('Remote end closed connection without response'))", "type": "ConnectionError"}, "server_saw": [["GET", "/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"]]}
dropped_img {"raised": {"bases": ["RequestException", "OSError", "Exception"], "is_MermaidError": false, "str": "('Connection aborted.', RemoteDisconnected('Remote end closed connection without response'))", "type": "ConnectionError"}, "server_saw": [["GET", "/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"], ["GET", "/img/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"]]}
refused {"raised": {"bases": ["RequestException", "OSError", "Exception"], "is_MermaidError": false, "str": "HTTPConnectionPool(host='127.0.0.1', port=<PORT>): Max retries exceeded with url: /svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9 (Caused by NewConnectionError(\"HTTPConnection(host='127.0.0.1', port=<PORT>): Failed to establish a new connection: [Errno 111] Connection refused\"))", "type": "ConnectionError"}, "server_saw": []}
server_empty {"raised": {"bases": ["RequestException", "OSError", "ValueError"], "is_MermaidError": false, "str": "Invalid URL '/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9': No scheme supplied. Perhaps you meant https:///svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9?", "type": "MissingSchema"}, "server_saw": []}
server_no_scheme {"raised": {"bases": ["RequestException", "OSError", "ValueError"], "is_MermaidError": false, "str": "Invalid URL '127.0.0.1/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9': No scheme supplied. Perhaps you meant https://127.0.0.1/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9?", "type": "MissingSchema"}, "server_saw": []}
server_trailing_slash {"img_response": {"status_code": 200, "text": "<11 bytes>"}, "server_saw": [["GET", "/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"], ["GET", "/img/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"]], "svg_response": {"status_code": 200, "text": "<svg></svg>"}}
server_with_path {"img_response": {"status_code": 200, "text": "<11 bytes>"}, "server_saw": [["GET", "/mermaid/svg/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"], ["GET", "/mermaid/img/Zmxvd2NoYXJ0IFRECkN7Im1zZy5lcnJvcigpPyJ9"]], "svg_response": {"status_code": 200, "text": "<svg></svg>"}}
empty_script {"img_response": {"status_code": 200, "text": "<11 bytes>"}, "server_saw": [["GET", "/svg/"], ["GET", "/img/"]], "svg_response": {"status_code": 200, "text": "<svg></svg>"}}
"###;

/// What the listener saw of one request: method, path, the header names in lower case, sorted.
type SeenRequest = (String, String, Vec<String>);

/// The probe's HTTP server, on 127.0.0.1, one request per connection.
struct Server {
    port: u16,
    mode: Arc<Mutex<String>>,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
        let port = listener.local_addr().expect("the address").port();
        let mode = Arc::new(Mutex::new("ok".to_string()));
        let seen: Arc<Mutex<Vec<SeenRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let (m2, s2) = (mode.clone(), seen.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                while !data.windows(4).any(|w| w == b"\r\n\r\n") {
                    match conn.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => data.extend_from_slice(&buf[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&data).into_owned();
                let mut lines = head.split("\r\n");
                let mut first = lines.next().unwrap_or("").split(' ');
                let method = first.next().unwrap_or("").to_string();
                let path = first.next().unwrap_or("").to_string();
                let mut names: Vec<String> = lines
                    .take_while(|l| !l.is_empty())
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, _)| k.trim().to_ascii_lowercase())
                    .collect();
                names.sort();
                s2.lock().unwrap().push((method, path.clone(), names));
                let kind = if path.contains("/img/") { "img" } else { "svg" };
                let mode = m2.lock().unwrap().clone();
                if mode == "drop" || (mode == "drop_img" && kind == "img") {
                    let _ = conn.shutdown(std::net::Shutdown::Both);
                    continue;
                }
                let (status, reason, ctype, body): (u16, &str, &str, Vec<u8>) = if mode == "ok"
                    || ((mode == "img_400" || mode == "drop_img") && kind == "svg")
                {
                    if kind == "svg" {
                        (200, "OK", "image/svg+xml", b"<svg></svg>".to_vec())
                    } else {
                        (
                            200,
                            "OK",
                            "image/jpeg",
                            b"\xff\xd8\xff\xe0\x00\x10JFIF\x00".to_vec(),
                        )
                    }
                } else if mode == "400" || mode == "img_400" {
                    (
                        400,
                        "Bad Request",
                        "text/plain; charset=utf-8",
                        PARSE_ERROR.as_bytes().to_vec(),
                    )
                } else if mode == "503" {
                    (
                        503,
                        "Service Unavailable",
                        "text/html",
                        b"<html>Service Unavailable</html>".to_vec(),
                    )
                } else {
                    (
                        404,
                        "Not Found",
                        "text/plain; charset=utf-8",
                        b"Not Found".to_vec(),
                    )
                };
                let mut answer = format!(
                    "HTTP/1.0 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                answer.extend_from_slice(&body);
                let _ = conn.write_all(&answer);
                let _ = conn.flush();
            }
        });
        Server { port, mode, seen }
    }
}

/// `[c.__name__ for c in type(e).__mro__[1:4]]` of the requests exceptions the probe meets.
fn bases(class: &str) -> Vec<&'static str> {
    match class {
        "ConnectionError" | "TooManyRedirects" => vec!["RequestException", "OSError", "Exception"],
        "MissingSchema" | "InvalidSchema" | "InvalidURL" => {
            vec!["RequestException", "OSError", "ValueError"]
        }
        other => panic!("no Python class tree for {other}"),
    }
}

/// `is_MermaidError` of a raised exception: always false, no type of the facade stands for it (02).
fn project_03(recorded: &str) -> Vec<String> {
    recorded
        .lines()
        .map(|l| {
            let (name, mut v) = split(l);
            if let Some(Value::Object(r)) = v.get_mut("raised") {
                r.remove("is_MermaidError");
            }
            line(&name, &v)
        })
        .collect()
}

#[test]
fn local_server_03() {
    let _env = codewiki::py::env::isolate();
    let server = Server::start();
    let port = server.port;
    let printed = std::cell::RefCell::new(Vec::new());
    let mask = |text: &str, other: Option<u16>| -> String {
        let mut t = text.to_string();
        for p in [Some(port), other].into_iter().flatten() {
            t = t
                .replace(&format!(":{p}"), ":<PORT>")
                .replace(&format!("port={p}"), "port=<PORT>");
        }
        t
    };
    let run = |label: &str,
               script: &str,
               mode: &str,
               server_url: Option<String>,
               other: Option<u16>| {
        *server.mode.lock().unwrap() = mode.to_string();
        server.seen.lock().unwrap().clear();
        codewiki::py::env::set(
            "MERMAID_INK_SERVER",
            &server_url.unwrap_or_else(|| format!("http://127.0.0.1:{port}")),
        );
        let transport = ReqwestTransport::without_proxies();
        let mut out = json!({});
        match Mermaid::new(script, &transport) {
            Err(e) => {
                out["raised"] = json!({"type": e.class_name(), "bases": bases(e.class_name()), "str": mask(&e.to_string(), other)});
            }
            Ok(diagram) => {
                for (name, r) in [
                    ("svg_response", &diagram.svg_response),
                    ("img_response", &diagram.img_response),
                ] {
                    // the body of a good /img/ answer is a picture: the source never reads it as text
                    let picture = name == "img_response" && r.status_code.is_some_and(|c| c < 300);
                    let text = if picture {
                        format!("<{} bytes>", r.content.as_ref().map_or(0, Vec::len))
                    } else {
                        r.text()
                    };
                    out[name] = json!({"status_code": r.status_code, "text": text});
                }
            }
        }
        let seen = server.seen.lock().unwrap().clone();
        out["server_saw"] = json!(seen
            .iter()
            .map(|(m, p, _)| json!([m, p]))
            .collect::<Vec<_>>());
        printed.borrow_mut().push(line(label, &out));
        seen
    };
    let seen = run("ok", FIXED, "ok", None, None);
    printed.borrow_mut().push(line(
        "ok_headers",
        &seen.first().map_or(Value::Null, |s| json!(s.2)),
    ));
    run("both_400", INVALID, "400", None, None);
    run("both_503", INVALID, "503", None, None);
    run("both_404", INVALID, "404", None, None);
    run("svg_200_img_400", INVALID, "img_400", None, None);
    run("dropped_svg", FIXED, "drop", None, None);
    run("dropped_img", FIXED, "drop_img", None, None);
    let free = TcpListener::bind("127.0.0.1:0").expect("a local port");
    let free_port = free.local_addr().expect("the address").port();
    drop(free);
    run(
        "refused",
        FIXED,
        "ok",
        Some(format!("http://127.0.0.1:{free_port}")),
        Some(free_port),
    );
    run("server_empty", FIXED, "ok", Some(String::new()), None);
    run(
        "server_no_scheme",
        FIXED,
        "ok",
        Some("127.0.0.1".to_string()),
        None,
    );
    run(
        "server_trailing_slash",
        FIXED,
        "ok",
        Some(format!("http://127.0.0.1:{port}/")),
        None,
    );
    run(
        "server_with_path",
        FIXED,
        "ok",
        Some(format!("http://127.0.0.1:{port}/mermaid")),
        None,
    );
    run("empty_script", "", "ok", None, None);
    compare(
        "03_local_server",
        &project_03(RECORDED_03),
        &printed.borrow(),
    );
}
