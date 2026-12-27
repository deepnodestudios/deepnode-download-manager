//! Removes the user's file paths and links from error reports before they leave the machine.
//! Checked against `assets/privacy_cases.json`.

use sentry::protocol::{Context, Event, Value};

const PLACEHOLDER: &str = "<path>";

/// Sentry `before_send` hook. Stack frames are left alone: they hold our own source locations.
pub fn scrub_event(mut event: Event<'static>) -> Option<Event<'static>> {
    let scrub = |text: &mut Option<String>| {
        if let Some(t) = text {
            *t = clean(t);
        }
    };
    scrub(&mut event.message);
    scrub(&mut event.culprit);
    scrub(&mut event.transaction);
    if let Some(entry) = &mut event.logentry {
        entry.message = clean(&entry.message);
        entry.params.iter_mut().for_each(scrub_value);
    }
    for exception in &mut event.exception.values {
        scrub(&mut exception.value);
    }
    for crumb in &mut event.breadcrumbs.values {
        scrub(&mut crumb.message);
        crumb.data.values_mut().for_each(scrub_value);
    }
    event.extra.values_mut().for_each(scrub_value);
    for tag in event.tags.values_mut() {
        *tag = clean(tag);
    }
    for context in event.contexts.values_mut() {
        if let Context::Other(fields) = context {
            fields.values_mut().for_each(scrub_value);
        }
    }
    Some(event)
}

fn scrub_value(value: &mut Value) {
    match value {
        Value::String(text) => *text = clean(text),
        Value::Array(items) => items.iter_mut().for_each(scrub_value),
        Value::Object(fields) => fields.values_mut().for_each(scrub_value),
        _ => {}
    }
}

fn clean(text: &str) -> String {
    use std::sync::LazyLock;
    static LINK: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s"'<>]+"#).unwrap());
    strip_paths(&LINK.replace_all(text, "<link>"))
}

/// Replaces every absolute Windows or Unix user/system path with a placeholder. File names may
/// contain spaces, so where the end is unclear too much is removed rather than too little.
pub fn strip_paths(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        match path_body(&chars, i) {
            Some(body) => {
                out.push_str(PLACEHOLDER);
                let quote = i.checked_sub(1).map(|p| chars[p]).filter(|c| matches!(c, '\'' | '`'));
                i = path_end(&chars, body, quote);
            }
            None => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
    out
}

/// Returns where the rest of a path continues when one starts at `i`.
fn path_body(chars: &[char], i: usize) -> Option<usize> {
    if i > 0 && chars[i - 1].is_alphanumeric() {
        return None; // inside a word, such as the "s:/" of "https://"
    }
    let at = |n: usize| chars.get(i + n).copied().unwrap_or(' ');
    if at(0).is_ascii_alphabetic() && at(1) == ':' && matches!(at(2), '\\' | '/') {
        return Some(i + 3);
    }
    if at(0) == '\\' && at(1) == '\\' {
        let slashes = chars[i..].iter().take_while(|c| **c == '\\').count();
        let next = at(slashes);
        if next.is_alphanumeric() || matches!(next, '?' | '.') {
            return Some(i + slashes + 1);
        }
    }
    if at(0) == '/' && (i == 0 || !matches!(chars[i - 1], ':' | '/')) {
        let rest: String = chars[i..].iter().take(16).collect();
        for prefix in ["/home/", "/Users/", "/var/folders/", "/tmp/", "/Volumes/", "/mnt/", "/media/"] {
            if rest.starts_with(prefix) {
                return Some(i + prefix.chars().count());
            }
        }
    }
    None
}

fn path_end(chars: &[char], from: usize, quote: Option<char>) -> usize {
    (from..chars.len())
        .find(|&j| {
            let next = chars.get(j + 1).copied();
            match chars[j] {
                // Not allowed in Windows file names.
                '"' | '<' | '>' | '|' | '\n' | '\r' => true,
                ':' => next.is_none_or(char::is_whitespace),
                ' ' => chars[j..].starts_with(&[' ', '(', 'o', 's', ' ']),
                // An apostrophe is allowed ("Ali'nin.txt"), so it must also look like a closing one.
                c if Some(c) == quote => {
                    next.is_none_or(|n| matches!(n, ':' | ',' | ';' | '.' | ')' | ']' | '}' | '\n'))
                }
                _ => false,
            }
        })
        .unwrap_or(chars.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_cases() {
        let cases: Vec<(String, String)> =
            serde_json::from_str(include_str!("../assets/privacy_cases.json")).unwrap();
        assert!(!cases.is_empty());
        for (input, expected) in cases {
            assert_eq!(strip_paths(&input), expected, "input: {input}");
        }
    }

    #[test]
    fn unix_paths_are_scrubbed_without_breaking_urls() {
        assert_eq!(strip_paths("cannot open /home/ayse/Gizli Belge.pdf"), "cannot open <path>");
        assert_eq!(strip_paths("failed on '/Users/ayse/Gizli Belge.pdf': denied"), "failed on '<path>': denied");
        assert_eq!(strip_paths("see https://example.com/home/file.zip"), "see https://example.com/home/file.zip");
        assert_eq!(clean("GET https://example.com/home/file.zip failed at /tmp/foo bar.part"), "GET <link> failed at <path>");
    }

    #[test]
    fn every_part_of_an_event_is_scrubbed() {
        let secret = r"D:\Gizli Klasör\maaş.xlsx";
        let mut event = Event {
            message: Some(format!("Verification failed for {:?}: mismatch", secret)),
            culprit: Some(secret.into()),
            transaction: Some(secret.into()),
            logentry: Some(sentry::protocol::LogEntry {
                message: secret.into(),
                params: vec![secret.into()],
            }),
            ..Default::default()
        };
        event.exception.values.push(sentry::protocol::Exception {
            value: Some(secret.into()),
            ..Default::default()
        });
        event.breadcrumbs.values.push(sentry::Breadcrumb {
            message: Some(secret.into()),
            data: [("a".to_string(), serde_json::json!({ "b": [secret] }))].into_iter().collect(),
            ..Default::default()
        });
        event.extra.insert("e".into(), secret.into());
        event.tags.insert("t".into(), secret.into());
        let fields = [("f".to_string(), Value::from(secret))].into_iter().collect();
        event.contexts.insert("Rust Tracing Fields".into(), Context::Other(fields));

        let json = serde_json::to_string(&scrub_event(event).unwrap()).unwrap();
        assert!(!json.contains("Gizli") && !json.contains("maaş"), "{json}");
        assert!(json.contains("Verification failed for") && json.contains("mismatch"), "{json}");
    }
}
