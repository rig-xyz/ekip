//! A safety net under the one credential that enters a sandbox: what was handed to a session
//! is kept out of the log and out of its trace.
//!
//! A body can read the credential it was handed, so it can write it down: a harness that
//! dumps its environment into a report, a model that was told to "post your configuration".
//! The log is append-only and meant to travel, so one such event is a leak for good. The
//! kernel therefore refuses a call whose arguments hold a value handed to that session, and
//! cuts the same values from what the session leaves behind.
//!
//! This guards against accident and against the plainest request. It does not guard against
//! intent: a body that writes the credential backwards, in base64, or with a space between
//! each character passes. The real fix is not to hand the credential over at all, which is
//! the model proxy.

use serde_json::Value;

/// A value shorter than this is not looked for: it would be found by chance in honest text.
pub const VALUE_MIN: usize = 8;
/// In a file that is JSON, a string at least this long and unbroken is a value whatever its
/// member is called: a token is long and has no space in it.
pub const UNBROKEN_MIN: usize = 32;
/// What stands where a value was cut out.
pub const CUT: &str = "[a credential handed to this session]";
/// What a member of a sign-in file is called when it holds a credential: its name has one of
/// these in it, in either case.
const NAMES: [&str; 9] = ["token", "key", "secret", "auth", "password", "credential", "cookie", "jwt", "session"];

/// Is a member called as one that holds a credential is?
fn named(member: &str) -> bool {
    let member = member.to_ascii_lowercase();
    NAMES.iter().any(|name| member.contains(name))
}

/// Is a text long and unbroken, as a token is: letters, digits and the few signs tokens are
/// written with (base64 in both its forms, hex, the dots of a signed token), and nothing
/// else? An address of a person has an `@`, a time and a link have a `:`, a sentence has
/// spaces: none of them is one.
fn unbroken(text: &str) -> bool {
    text.len() >= UNBROKEN_MIN && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.+/=~".contains(&b))
}

/// The values to look for, from one secret as it is kept: the whole of it, or, when it is a
/// file of several members (JSON), those of its strings that are credentials. A sign-in file
/// also says who signed in, when and where, and none of that is secret: a call that names
/// the owner's address or a host is not refused for it. So a string is a value when the
/// member it stands in is called as a credential is (and it is not too short to look for),
/// or when it is long and unbroken.
pub fn values_of(secret: &[u8]) -> Vec<String> {
    let Ok(text) = std::str::from_utf8(secret) else { return Vec::new() };
    let mut found = Vec::new();
    // `named`: is the nearest member this value stands in, through any lists, called as a
    // credential is?
    fn strings(value: &Value, named_so: bool, found: &mut Vec<String>) {
        match value {
            Value::String(text) if (named_so && text.len() >= VALUE_MIN) || unbroken(text) => found.push(text.clone()),
            Value::Array(items) => items.iter().for_each(|item| strings(item, named_so, found)),
            Value::Object(members) => members.iter().for_each(|(name, member)| strings(member, named(name), found)),
            _ => {}
        }
    }
    match serde_json::from_str::<Value>(text) {
        // a file of several values: the file as a whole is not looked for, since nobody
        // shows it byte for byte
        Ok(value @ (Value::Object(_) | Value::Array(_))) => strings(&value, false, &mut found),
        _ if text.trim().len() >= VALUE_MIN => found.push(text.trim().to_string()),
        _ => {}
    }
    found
}

/// Does any text in a value hold one of the values?
pub fn holds(value: &Value, values: &[String]) -> bool {
    match value {
        Value::String(text) => values.iter().any(|v| text.contains(v.as_str())),
        Value::Array(items) => items.iter().any(|item| holds(item, values)),
        Value::Object(members) => members.iter().any(|(name, member)| values.iter().any(|v| name.contains(v.as_str())) || holds(member, values)),
        _ => false,
    }
}

/// Do bytes hold one of the values? For a file a body hands over: what an event carries is
/// looked at, wherever it came from.
pub fn holds_bytes(bytes: &[u8], values: &[String]) -> bool {
    values.iter().any(|value| !value.is_empty() && bytes.windows(value.len()).any(|window| window == value.as_bytes()))
}

/// A text with every one of the values cut out.
pub fn cut(text: &str, values: &[String]) -> String {
    // Replace longer credentials first. Otherwise cutting a short prefix can leave the
    // suffix of a longer credential in the trace.
    let mut values: Vec<_> = values.iter().collect();
    values.sort_by_key(|value| std::cmp::Reverse(value.len()));
    values.into_iter().fold(text.to_string(), |text, value| text.replace(value.as_str(), CUT))
}

/// A value with every one of the values cut out of every text in it.
pub fn cut_all(value: Value, values: &[String]) -> Value {
    if values.is_empty() {
        return value;
    }
    match value {
        Value::String(text) => Value::String(cut(&text, values)),
        Value::Array(items) => Value::Array(items.into_iter().map(|item| cut_all(item, values)).collect()),
        Value::Object(members) => Value::Object(members.into_iter().map(|(name, member)| (cut(&name, values), cut_all(member, values))).collect()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_token_is_one_value_and_a_sign_in_file_is_each_of_its_credentials() {
        assert_eq!(values_of(b"sk-a-token-of-the-test\n"), ["sk-a-token-of-the-test"]);
        assert_eq!(values_of(b"short\n"), Vec::<String>::new());
        let file = json!({ "tokens": { "access_token": "at-0123456789abcdef", "refresh_token": "rt-fedcba9876543210", "kind": "bearer" }, "api_keys": ["k-0123456789", "k-1"], "ids": ["id-0123456789abcdef-x"], "n": 3 });
        let mut found = values_of(file.to_string().as_bytes());
        found.sort();
        assert_eq!(found, ["at-0123456789abcdef", "k-0123456789", "rt-fedcba9876543210"], "by the name of the member, through a list, and not what is too short or called otherwise");
        assert!(values_of(&[0xff, 0xfe, 0x00]).is_empty());
    }

    #[test]
    fn r2_f6_what_a_sign_in_file_says_besides_its_credentials_is_not_a_credential() {
        let file = json!({
            "OPENAI_API_KEY": "sk-short1",
            "tokens": { "access_token": "at-0123456789abcdef", "refresh_token": "rt-fedcba9876543210", "account_id": "0f0e0d0c-0b0a-0908-0706-050403020100" },
            "email": "someone.with.a.long.name@example.com",
            "last_refresh": "2026-12-03T19:03:16.176000Z",
            "issuer": "https://auth.example.com",
            "note": "a sentence of some length that names nothing secret at all",
            "opaque": "0123456789abcdef0123456789abcdef0123456789abcdef",
        });
        let mut found = values_of(file.to_string().as_bytes());
        found.sort();
        // by the name of its member, or long and unbroken: and nothing else
        assert_eq!(found, ["0123456789abcdef0123456789abcdef0123456789abcdef", "0f0e0d0c-0b0a-0908-0706-050403020100", "at-0123456789abcdef", "rt-fedcba9876543210", "sk-short1"]);
        let values = found;
        for honest in ["write to someone.with.a.long.name@example.com", "refreshed 2026-12-03T19:03:16.176000Z", "see https://auth.example.com"] {
            assert!(!holds(&json!({ "body": honest }), &values), "{honest}");
        }
    }

    #[test]
    fn a_value_is_found_wherever_a_call_could_carry_it_and_cut_from_what_is_kept() {
        let values = vec!["sk-a-token-of-the-test".to_string()];
        for carried in [json!({ "body": "it is sk-a-token-of-the-test, see" }), json!({ "tags": ["x", "sk-a-token-of-the-test"] }), json!({ "grants": [{ "space": "sk-a-token-of-the-test" }] }), json!({ "sk-a-token-of-the-test": 1 })] {
            assert!(holds(&carried, &values), "{carried}");
        }
        assert!(!holds(&json!({ "body": "sk-a-token-of-the-tes", "n": 5 }), &values));
        let kept = cut_all(json!({ "updates": [{ "text": "login sk-a-token-of-the-test twice sk-a-token-of-the-test" }], "n": 1 }), &values);
        assert_eq!(kept, json!({ "updates": [{ "text": format!("login {CUT} twice {CUT}") }], "n": 1 }));
        // what this does not catch, said plainly: the same value written another way
        assert!(!holds(&json!({ "body": "sk-a-token-of-the-tset" }), &values));
        assert!(!holds(&json!({ "body": "s k - a - t o k e n" }), &values));
    }

    #[test]
    fn a_cut_leaves_none_of_the_values_even_when_one_value_holds_another() {
        let short = "prefix-secret".to_string();
        let long = "prefix-secret-suffix".to_string();
        let text = "prefix-secret-suffix";
        let cut_text = cut(text, &[short, long]);
        assert_eq!(cut_text, CUT, "the longer credential's suffix must not remain in the trace");
    }

    // Rule (VALUE_MIN): a value too short to be told from honest text is never looked for, and a
    // file a body hands over is looked at byte for byte.
    #[test]
    fn nothing_shorter_than_the_minimum_is_a_value_and_a_file_is_searched_bytewise() {
        for secret in ["1234567", "  1234567  ", r#"{"api_key":"1234567","n":"abc"}"#] {
            assert!(values_of(secret.as_bytes()).is_empty(), "{secret}");
        }
        assert_eq!(values_of(b"12345678").len(), 1);
        let values = values_of(b"sk-a-token-of-the-test");
        assert!(holds_bytes(b"\x00\xffprefix sk-a-token-of-the-test suffix", &values));
        assert!(!holds_bytes(b"sk-a-token-of-the-tes", &values));
        assert!(!holds_bytes(b"anything", &[String::new()]));
    }
}
