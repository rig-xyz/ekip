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

/// The same, asked more widely: for words where taking out too much costs little.
fn names_one(member: &str) -> bool {
    let member = member.to_ascii_lowercase();
    named(&member) || ["passwd", "passphrase", "pwd", "bearer"].iter().any(|n| member.contains(n)) || member.split(['-', '_', '.']).any(|w| ["pass", "pw", "pin", "pat"].contains(&w))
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

/// What a session was handed, for the two uses there are of it.
#[derive(Clone, Debug, Default)]
pub struct Handed {
    /// Long enough not to be found by chance: a post that holds one is refused.
    pub known: Vec<String>,
    /// All of it, whatever its length, and each line of what has several: taken out of the words
    /// of a session that failed, where taking out too much costs little.
    pub every: Vec<String>,
}

impl Handed {
    pub fn add(&mut self, secret: &[u8]) {
        fn named_strings(value: &Value, named_so: bool, every: &mut Vec<String>) {
            match value {
                Value::String(text) if named_so => every.push(text.clone()),
                Value::Number(n) if named_so => every.push(n.to_string()),
                Value::Array(items) => items.iter().for_each(|item| named_strings(item, named_so, every)),
                Value::Object(members) => members.iter().for_each(|(name, member)| named_strings(member, names_one(name), every)),
                _ => {}
            }
        }
        let known = values_of(secret);
        self.every.extend(known.iter().cloned());
        self.known.extend(known);
        let text = String::from_utf8_lossy(secret);
        self.every.push(text.trim().to_string());
        match serde_json::from_str::<Value>(&text) {
            // the lines of such a file are brackets and names, and say nothing
            Ok(value @ (Value::Object(_) | Value::Array(_))) => named_strings(&value, false, &mut self.every),
            _ => self.every.extend(text.lines().map(|line| line.trim().to_string())),
        }
        self.every.retain(|value| !value.trim().is_empty());
    }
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

/// What stands where something was taken out that may be a credential nobody handed over.
pub const MASKED: &str = "[taken out: it may be a credential]";
/// What a credential of a known kind begins with.
const BEGINS: [&str; 21] = ["sk-", "sk_", "rk_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "xoxb-", "xoxp-", "xoxa-", "xapp-", "AKIA", "ASIA", "AIza", "ya29.", "eyJ", "npm_", "sess-"];

/// 0.2.4: the words of a session that failed, or of a harness that is checked, as they may be kept
/// and shown. Every value handed to it goes, whatever its length. An open agent signs in by itself,
/// so ekip does not know its credentials: what is named as one goes, by the name alone and without
/// a look at the value (`password=…`, `"token": "…"`, `--key …`, `Bearer …`), and so do what begins as a
/// known kind does, the sign-in part of a link, and what is long and unbroken, a commit's id too.
/// This takes out honest words now and then ("token: expired"), which is the price.
///
/// Everything is looked for in the words as they came, and only then taken out, all of it at once.
/// So no value that was handed over, however short, hides a name by being taken out of it, and
/// nothing taken out leaves a piece of what it overlaps.
///
/// Not found: a short credential nobody handed over with no such name before it, the later words of
/// one that has spaces and no quotes, and one that is written another way.
pub fn clean(text: &str, every: &[String]) -> String {
    // one sign stands for each mark that is there already, so that no mark is read as words
    let signs = |text: &str| text.replace([HANDED_HERE, MASKED_HERE], " ").replace(CUT, &HANDED_HERE.to_string()).replace(MASKED, &MASKED_HERE.to_string());
    let (text, every) = (signs(text), every.iter().map(|v| signs(v)).collect::<Vec<_>>());
    take_out(&text, handed_in(&text, &every, 1), unnamed_in(&text)).replace(HANDED_HERE, CUT).replace(MASKED_HERE, MASKED)
}

const HANDED_HERE: char = '\u{1}';
const MASKED_HERE: char = '\u{2}';

/// A place in a text: where it begins, and where it is over.
type Place = (usize, usize);

/// The text without these places. Those that overlap go as one, with one mark: that of a value
/// handed over when such a value is all there is to it.
fn take_out(text: &str, handed: Vec<Place>, masked: Vec<Place>) -> String {
    let mut places: Vec<(Place, char)> = handed.into_iter().map(|p| (p, HANDED_HERE)).chain(masked.into_iter().map(|p| (p, MASKED_HERE))).collect();
    places.sort_unstable_by_key(|((from, to), sign)| (*from, std::cmp::Reverse(*to), *sign));
    let (mut out, mut done, mut places) = (String::with_capacity(text.len()), 0, places.into_iter().peekable());
    while let Some(((from, mut to), mut sign)) = places.next() {
        while let Some(((_, end), other)) = places.next_if(|((at, _), _)| *at < to) {
            if end > to {
                (to, sign) = (end, sign.max(other));
            }
        }
        out.push_str(&text[done..from]);
        out.push(if &text[from..to] == "\u{1}" { HANDED_HERE } else { sign });
        done = to;
    }
    out + &text[done..]
}

/// Where a text has what may be a credential, by a name before it or by its looks.
fn unnamed_in(text: &str) -> Vec<Place> {
    let part = |c: char| c.is_ascii_alphanumeric() || "-_.+/~%".contains(c);
    let (mut found, mut at) = (Vec::new(), 0);
    while let Some(from) = text[at..].find(part).map(|n| at + n) {
        let rest = &text[from..];
        let piece = &rest[..rest.find(|c| !part(c)).unwrap_or(rest.len())];
        if piece.starts_with("//") && text[..from].ends_with(':') {
            let link = &rest[..rest.find(|c: char| c.is_whitespace() || "\"'`".contains(c)).unwrap_or(rest.len())];
            if let Some(end) = link.rfind('@').filter(|end| link[2..*end].contains(':') || !link[2..*end].contains('/')) {
                if end > 2 {
                    found.push((from + 2, from + end));
                }
                at = from + end;
                continue;
            }
        }
        by_looks(piece, from, &mut found);
        // what stands after it is looked at too, as a value and then as a name itself: "Bearer Bearer …"
        at = from + piece.len();
        found.extend(value_of(piece, &text[at..]).map(|(a, b)| (at + a, at + b)));
    }
    found
}

/// Where the credential is that a name says comes after it, when the name says so.
fn value_of(name: &str, after: &str) -> Option<(usize, usize)> {
    let last = name.rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    let scheme = |word: &str| ["bearer", "basic"].iter().any(|s| word.eq_ignore_ascii_case(s));
    // what an error is called is no name of a credential: "authentication_error: …"
    let named = names_one(&last) && !["error", "exception", "failure"].iter().any(|end| last.ends_with(end));
    let blank = |c: char| c.is_whitespace();
    let quote = |c: char| "\"'`".contains(c);
    // the quote that closes the name, and then the sign
    let sign = after.trim_start_matches(|c| blank(c) || quote(c) || c == '\\');
    let value = [":=", "=>", ":", "="].iter().find_map(|s| sign.strip_prefix(s)).filter(|_| named);
    let assigned = value.is_some();
    let value = value.or_else(|| Some(after).filter(|a| a.starts_with(blank) && (scheme(&last) || (named && name.starts_with("--")))))?.trim_start();
    let start = after.len() - value.len();
    let line = value.find(['\n', '\r']).unwrap_or(value.len());
    let word = value.find(blank).unwrap_or(value.len());
    // in quotes: to the one that closes it, and not to one written with more `\` before it
    let slashes = value.len() - value.trim_start_matches('\\').len();
    if let Some(open) = value[slashes..].chars().next().filter(|c| quote(*c)) {
        let from = slashes + 1;
        let inside = &value[from..];
        let end = inside.match_indices(open).map(|(at, _)| at - (inside[..at].len() - inside[..at].trim_end_matches('\\').len())..at).find(|run| run.len() <= slashes).map_or(inside.len(), |run| run.start);
        return (end > 0).then_some((start + from, start + from + end));
    }
    let end = if assigned && scheme(&value[..word]) && word < line {
        return None; // "Authorization: Bearer …": the next word says it
    } else if last.ends_with("authorization") || last.ends_with("cookie") || value.starts_with(['{', '[']) {
        line
    } else if after.starts_with(quote) || after.starts_with('\\') {
        // a number in JSON
        value.find(|c: char| blank(c) || ",}]".contains(c)).unwrap_or(value.len())
    } else {
        word
    };
    (end > 0).then_some((start, start + end))
}

/// What looks like a credential by itself in an unbroken piece of text, which begins at `at`. Of a
/// path that is only the folder or the file that does.
fn by_looks(piece: &str, mut at: usize, found: &mut Vec<Place>) {
    let path = piece.contains('/') && (piece.starts_with(['/', '~', '.']) || piece.contains("//"));
    for name in piece.split(|c| path && c == '/') {
        if looks_like_one(name) {
            found.push((at, at + name.len()));
        }
        at += name.len() + 1;
    }
}

fn looks_like_one(piece: &str) -> bool {
    // the word the node gives a body in a credential's place opens nothing but its own proxy, for
    // one session: `body --check` shows it to say which of the two the harness had
    if piece.strip_prefix(crate::NAME).and_then(|p| p.strip_prefix("-stand-in-")).is_some_and(|p| p.bytes().all(|b| b.is_ascii_hexdigit())) {
        return false;
    }
    if piece.len() >= VALUE_MIN + 4 && BEGINS.iter().any(|b| piece.starts_with(b)) {
        return true;
    }
    // of words and numbers put together, as a model's name is, or not
    let word = |w: &str| w.len() < 4 || (w.len() < UNBROKEN_MIN && (w.bytes().all(|b| b.is_ascii_digit()) || (w.bytes().all(|b| b.is_ascii_alphabetic()) && !w.bytes().skip(1).any(|b| b.is_ascii_uppercase() != w.as_bytes()[w.len() - 1].is_ascii_uppercase()))));
    unbroken(piece) && !piece.split(['-', '_', '.', '/']).all(word)
}

/// A text with every one of the values cut out, and what is left of one where the text was
/// shortened.
pub fn cut(text: &str, values: &[String]) -> String {
    // a text of the log may hold the sign itself, which is not a mark there
    let (mut out, mut done) = (String::with_capacity(text.len()), 0);
    let mut places = handed_in(text, values, PIECE_MIN);
    places.sort_unstable();
    for (from, to) in places {
        if from >= done {
            out.push_str(&text[done..from]);
            out.push_str(CUT);
        }
        done = done.max(to);
    }
    out + &text[done..]
}

/// In an ordinary text a beginning of a value shorter than this is not looked for at a cut.
const PIECE_MIN: usize = 4;

/// Every place where one of the values stands, also those that overlap. `clip_text` says with a mark
/// that it shortened a text, and the piece before the mark may begin a value: at least `piece_min` of it.
fn handed_in(text: &str, values: &[String], piece_min: usize) -> Vec<Place> {
    let values = || values.iter().filter(|v| !v.trim().is_empty());
    let mut places = Vec::new();
    for value in values() {
        let mut from = 0;
        while let Some(at) = text[from..].find(value.as_str()).map(|at| from + at) {
            places.push((at, at + value.len()));
            from = at + text[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    for (at, _) in text.match_indices(" bytes more]") {
        let Some(open) = text[..at].rfind('[').filter(|open| text[open + 1..at].bytes().all(|b| b.is_ascii_digit())) else { continue };
        let left = |v: &String| (piece_min..v.len()).rev().find(|n| v.is_char_boundary(*n) && text[..open].ends_with(&v[..*n]));
        places.extend(values().filter_map(left).max().map(|n| (open - n, open)));
    }
    places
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
    fn what_a_shortened_text_keeps_of_a_value_is_cut_too() {
        let values = vec!["EXAMPLE-CREDENTIAL".to_string()];
        for pad in 980..1002 {
            let text = crate::acp::clip_text(&format!("{} {} and more", "x".repeat(pad), values[0]), 1_000);
            let said = cut(&text, &values);
            assert!(!said.contains("EXAM"), "{pad}: {}", &said[970..]);
            assert!(said.contains(" bytes more]"));
        }
        assert_eq!(cut("[x bytes more] EXAMPLE-CRED [3 bytes more]", &values), "[x bytes more] EXAMPLE-CRED [3 bytes more]", "it is not at the cut");
    }

    #[test]
    fn what_looks_like_a_credential_is_taken_out_of_a_harness_s_words() {
        for (said, secret) in [
            ("Authorization: Bearer abc123def", "abc123def"),
            ("401 with \"x-api-key\": \"p4ss!w@rd\", go on", "p4ss!w@rd"),
            ("{\\\"access_token\\\":\\\"zz9-plural\\\"}", "zz9-plural"),
            ("MY_PASSWORD=hunter2 npm start", "hunter2"),
            ("key sk-ant-short99 refused", "sk-ant-short99"),
            (concat!("cannot reach https:", "//ada:hunter2", "@example.com/x"), "hunter2"),
            ("GET /v1?key=AbCdEfGhIj&x=1", "AbCdEfGhIj"),
            ("saw eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln", "eyJhb"),
            ("saw 0f0e0d0c0b0a09080706050403020100", "0f0e0d"),
            ("password=correcthorse", "correct"),
            ("password=p@ssword!", "p@ss"),
            ("password=!,;)]}x", ",;)"),
            ("Password: 'two words', then", "words"),
            ("{\"token\":\"a\\\"b c\",\"n\":1}", "b c"),
            ("{\"pin\":1234,\"n\":1}", "1234"),
            ("{\"api_keys\": [\"k1\", \"k2\"]}", "k2"),
            ("Bearer abcdefghijkl", "abcd"),
            ("Bearer Bearer abcdef", "abcd"),
            ("token: Bearer abcdef", "abcd"),
            ("authorization: Digest username=ada, response=xyz", "xyz"),
            ("Set-Cookie: a=b; c=dee", "dee"),
            ("ran login --password correcthorse now", "correct"),
            ("DB_PASS => tiny", "tiny"),
            (concat!("postgres:", "//ada:p,w)d", "@db.example.com/x"), "p,w"),
            ("saw QWxhZGRpbjpvcGVuIHNlc2FtZQ/0123456789+abc", "QWxh"),
        ] {
            let left = clean(said, &[]);
            assert!(!left.contains(secret) && left.contains(MASKED), "{said} -> {left}");
            assert_eq!(clean(&left, &[]), left, "a second time changes nothing");
        }
        for honest in [
            "session/prompt: Internal error: The model 'us.anthropic.claude-sonnet-4-5-20250929-v1' is not available on your plan",
            "exit status: 3: cannot open /srv/ada/projects/a-long-name-of-a-folder/src/lib.rs:12",
            "authentication_error: Invalid x-api-key",
            "rate limited: 4000 tokens a minute, see https://docs.example.com/limits",
            "session/prompt: Internal error: no such file",
            "thread 'main' panicked at src/main.rs:12:5: index out of bounds",
            "bad login ekip-stand-in-0f0e0d0c0b0a09080706050403020100",
        ] {
            assert_eq!(clean(honest, &[]), honest);
        }
    }

    #[test]
    fn a_path_loses_only_the_name_that_looks_like_a_credential() {
        let id = "0f0e0d0c0b0a09080706050403020100";
        assert_eq!(clean(&format!("no file /tmp/{id}/main.rs here"), &[]), format!("no file /tmp/{MASKED}/main.rs here"));
    }

    #[test]
    fn every_value_handed_over_is_taken_out_whatever_its_length() {
        let mut handed = Handed::default();
        handed.add(b"tiny777\n");
        handed.add(b"first line\nsecond line\n");
        handed.add(br#"{"password":"abc","pin":4711,"account":"ada"}"#);
        assert_eq!(handed.known, ["first line\nsecond line"], "what a post is refused for stays as it was");
        let said = clean("tiny777, tiny77[9 bytes more], second line, abc and 4711 of ada", &handed.every);
        assert_eq!(said, format!("{CUT}, {CUT}[9 bytes more], {CUT}, {CUT} and {CUT} of ada"));
        // values that overlap, and one that is in the mark itself
        let every = ["abX", "Xyz123", "a", "credential"].map(String::from);
        assert_eq!(clean("-abXyz123- a", &every), format!("-{CUT}- {CUT}"));
    }

    /// A value handed over that stands in a name, in a mark, in another value or across the end of one
    /// hides nothing: what is named goes whole, and so does every value.
    #[test]
    fn no_value_handed_over_hides_a_credential_from_its_name() {
        assert_eq!(clean("password=rosebud Bearer violet", &["a".into()]), format!("p{CUT}ssword={MASKED} Be{CUT}rer {MASKED}"));
        assert_eq!(clean("a  b", &["".into(), " ".into(), "\t\n".into()]), "a  b", "blanks are no value");
        // the capitals are the two credentials, and stand nowhere else
        let said = "refused: password=QXJ, \"api_key\": \"XQ ZJ\" and Bearer ZQWX in 3 tries";
        let letters: Vec<char> = "abdeikoprswy_".chars().collect();
        let mut values: Vec<String> = letters.iter().flat_map(|a| letters.iter().map(move |b| format!("{a}{b}")).chain([a.to_string()])).collect();
        // over the ends of a name and of a value, the signs, and pieces of the marks
        values.extend(["d=", "=Q", "=", ":", "\"", "J,", "XJ, \"a", "r Z", "Bearer", "Bearer Z", "password=QX", "QW", "X", "[", "]", "it may be", "\u{1}", "\u{2}", CUT, MASKED].map(String::from));
        for (n, value) in values.iter().enumerate() {
            // alone, and with others that it may hold or overlap
            for every in [vec![value.clone()], vec![value.clone(), values[(n * 7 + 3) % values.len()].clone(), values[(n * 31 + 11) % values.len()].clone()]] {
                let left = clean(said, &every);
                let words = left.replace(CUT, "\n").replace(MASKED, "\n");
                assert!(!words.contains(['Q', 'X', 'J', 'Z', 'W']), "{every:?}: {left}");
                assert!(every.iter().all(|v| !words.contains(v.as_str())), "{every:?}: {left}");
                let twice = clean(&left, &every).replace(CUT, "\n").replace(MASKED, "\n");
                assert!(!twice.contains(['Q', 'X', 'J', 'Z', 'W']), "{every:?}: {twice}");
            }
        }
    }

    #[test]
    fn taking_out_comes_to_an_end_for_every_short_text() {
        // a word that began with a dot and held no slash was looked at for ever, and ended the node
        for honest in ["...", "waiting ... ~ .hidden", "./run ../x ~/y"] {
            assert_eq!(clean(honest, &[]), honest);
        }
        let signs = [".", "~", "/", "@", ":", "=", " ", "\"", "a", "é", "key", "Bearer", "https"];
        for n in 0..signs.len().pow(4) {
            let text: String = (0..4).map(|at| signs[n / signs.len().pow(at) % signs.len()]).collect();
            clean(&text, &[]);
        }
    }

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
