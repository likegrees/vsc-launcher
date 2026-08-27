//! Minimal JSONC support: VS Code's `.vscode/*.json` files permit `//` and
//! `/* */` comments plus trailing commas, none of which `serde_json` accepts.
//!
//! Rather than pull in a full alternative parser we normalise the text into
//! strict JSON first, preserving byte offsets so that any parse error reported
//! by `serde_json` still points at the right place in the original file.

/// Rewrite JSONC into strict JSON.
///
/// Comments and trailing commas are replaced with spaces, so the output has the
/// same length as the input and error offsets stay meaningful.
pub fn strip(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    // Byte offsets of commas that are still candidates for being trailing.
    let mut pending_comma: Option<usize> = None;
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let start = i;
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => i += 2,
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                let end = i.min(bytes.len());
                out.extend_from_slice(&bytes[start..end]);
                pending_comma = None;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    out.push(b' ');
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                let start = i;
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                let end = i.min(bytes.len());
                // Keep newlines so line numbers in errors are preserved.
                for &b in &bytes[start..end] {
                    out.push(if b == b'\n' { b'\n' } else { b' ' });
                }
            }
            b',' => {
                pending_comma = Some(out.len());
                out.push(b',');
                i += 1;
            }
            b']' | b'}' => {
                if let Some(pos) = pending_comma.take() {
                    out[pos] = b' ';
                }
                out.push(bytes[i]);
                i += 1;
            }
            b if b.is_ascii_whitespace() => {
                out.push(b);
                i += 1;
            }
            _ => {
                pending_comma = None;
                out.push(bytes[i]);
                i += 1;
            }
        }
    }

    // Safety: we only ever copy whole UTF-8 sequences or emit ASCII.
    String::from_utf8(out).expect("stripping preserves UTF-8 boundaries")
}

/// Parse JSONC text into any deserialisable type.
pub fn from_str<T: serde::de::DeserializeOwned>(input: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(&strip(input))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(input: &str) -> serde_json::Value {
        from_str(input).expect("should parse")
    }

    #[test]
    fn passes_through_plain_json() {
        assert_eq!(parse(r#"{"a":1}"#), json!({"a": 1}));
    }

    #[test]
    fn strips_line_comments() {
        let src = r#"{
            // the label shown in the picker
            "label": "build" // trailing note
        }"#;
        assert_eq!(parse(src), json!({"label": "build"}));
    }

    #[test]
    fn strips_block_comments() {
        let src = r#"{ /* leading */ "a": 1, /* between
            spanning lines */ "b": 2 }"#;
        assert_eq!(parse(src), json!({"a": 1, "b": 2}));
    }

    #[test]
    fn keeps_comment_like_text_inside_strings() {
        let src = r#"{"command": "echo // not a comment /* nor this */"}"#;
        assert_eq!(
            parse(src),
            json!({"command": "echo // not a comment /* nor this */"})
        );
    }

    #[test]
    fn keeps_escaped_quotes_inside_strings() {
        let src = r#"{"command": "echo \"hi\" // still a string"}"#;
        assert_eq!(
            parse(src),
            json!({"command": r#"echo "hi" // still a string"#})
        );
    }

    #[test]
    fn strips_trailing_comma_in_object() {
        assert_eq!(parse(r#"{"a": 1,}"#), json!({"a": 1}));
    }

    #[test]
    fn strips_trailing_comma_in_array() {
        assert_eq!(parse(r#"[1, 2, 3,]"#), json!([1, 2, 3]));
    }

    #[test]
    fn strips_trailing_comma_followed_by_comment() {
        let src = r#"{
            "a": 1, // note
        }"#;
        assert_eq!(parse(src), json!({"a": 1}));
    }

    #[test]
    fn strips_nested_trailing_commas() {
        let src = r#"{"tasks": [{"label": "a",},],}"#;
        assert_eq!(parse(src), json!({"tasks": [{"label": "a"}]}));
    }

    #[test]
    fn keeps_commas_that_are_not_trailing() {
        assert_eq!(parse(r#"[1, 2]"#), json!([1, 2]));
    }

    #[test]
    fn preserves_byte_offsets_so_errors_point_at_the_original_text() {
        let src = "{\n  // comment\n  \"a\": oops\n}";
        let err = from_str::<serde_json::Value>(src).unwrap_err();
        assert_eq!(err.line(), 3);
    }

    #[test]
    fn handles_non_ascii_content() {
        let src = r#"{"label": "caffè ☕", /* nota */ "n": 1}"#;
        assert_eq!(parse(src), json!({"label": "caffè ☕", "n": 1}));
    }

    #[test]
    fn handles_unterminated_string_without_panicking() {
        let _ = from_str::<serde_json::Value>(r#"{"a": "unterminated"#);
    }

    #[test]
    fn handles_unterminated_block_comment_without_panicking() {
        let _ = from_str::<serde_json::Value>("{ /* never closed");
    }
}
