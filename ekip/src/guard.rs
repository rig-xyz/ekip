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

/// The same, asked more widely, of a piece of a harness's words: there taking out too much costs
/// little. In either case, anywhere in the piece; the short ones as the end of a part of it.
fn names_one(piece: &str) -> bool {
    let piece = piece.to_ascii_lowercase();
    named(&piece) || says_it_alone(&piece) || ["pass", "pwd", "cred", "signature"].iter().any(|n| piece.contains(n)) || parts(&piece).any(|w| ["pw", "pin", "pat", "otp", "sig"].iter().any(|n| w.ends_with(n)))
}

/// A name that a credential follows with no sign between them: `Bearer …`, `password …`, `--key …`.
fn says_it_alone(piece: &str) -> bool {
    let piece = piece.to_ascii_lowercase();
    ["password", "passwd", "passphrase", "passcode", "bearer"].iter().any(|n| piece.contains(n)) || parts(&piece).any(|w| w == "basic") || (piece.starts_with('-') && named(&piece))
}

fn parts(piece: &str) -> impl Iterator<Item = &str> {
    piece.split(|c: char| !c.is_ascii_alphabetic())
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
    /// All of it, in each form a program that got it may print, whatever the length (`forms`).
    /// Taken out of the words of a session that failed, where taking out too much costs little.
    pub every: Vec<String>,
}

impl Handed {
    pub fn add(&mut self, secret: &[u8]) {
        self.known.extend(values_of(secret));
        self.every.extend(forms(&String::from_utf8_lossy(secret)));
    }
}

/// What a program that was handed a secret may print of it: the whole; of plain text each line, and
/// each word between blanks and the signs that part a name from a value; of JSON each text and
/// number. And each of these once more as JSON writes it. The names of JSON's members are not
/// values, and a text that is itself JSON is not looked into.
fn forms(secret: &str) -> Vec<String> {
    let secret = secret.trim_start_matches('\u{feff}').trim();
    let mut all = vec![secret.to_string()];
    // read without its numbers, since one that is out of range is JSON too
    let json = serde_json::from_str::<serde::de::IgnoredAny>(secret).is_ok();
    let nested = secret.starts_with(['{', '[']);
    if json || nested {
        json_forms(secret, &mut all);
    }
    // the lines of a JSON file are brackets and names, and say nothing
    if !(json && nested) {
        all.extend(secret.lines().map(String::from));
        all.extend(secret.split(|c: char| c.is_whitespace() || "=:@,;\"'`".contains(c)).map(String::from));
    }
    let trimmed: Vec<String> = all.iter().map(|form| form.trim().to_string()).collect();
    all.extend(trimmed);
    all.sort_unstable();
    all.dedup();
    let written: Vec<String> = all.iter().flat_map(|form| as_json_writes(form)).collect();
    all.extend(written);
    all.retain(|form| !form.trim().is_empty());
    all.sort_unstable();
    all.dedup();
    all
}

/// The texts and numbers of JSON, from its source: a parsed value has rounded a long number, and
/// has lost the first of two members of one name.
fn json_forms(source: &str, all: &mut Vec<String>) {
    let bytes = source.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let from = at;
        at += 1;
        if bytes[from] == b'"' {
            while at < bytes.len() && bytes[at] != b'"' {
                at += if bytes[at] == b'\\' { 2 } else { 1 };
            }
            let end = at.min(bytes.len());
            at = end + 1;
            if source.get(at..).is_some_and(|rest| rest.trim_start().starts_with(':')) {
                continue; // a member's name
            }
            all.push(source[from + 1..end].to_string());
            if let Ok(text) = serde_json::from_str::<String>(source.get(from..at).unwrap_or_default()) {
                // a key file kept in one text is printed line by line
                all.extend(text.lines().map(String::from));
                all.push(text);
            }
        } else if bytes[from] == b'-' || bytes[from].is_ascii_digit() {
            while at < bytes.len() && (bytes[at].is_ascii_digit() || b"+-.eE".contains(&bytes[at])) {
                at += 1;
            }
            // as written, and as programs write what they read
            let number = &source[from..at];
            all.push(number.to_string());
            all.extend(serde_json::from_str::<serde_json::Number>(number).map(|n| n.to_string()));
            if let Some(n) = number.parse::<f64>().ok().filter(|n| n.is_finite()) {
                all.extend([n.to_string(), format!("{n:?}"), format!("{n:e}"), format!("{n:e}").replace('e', "e+")]);
            }
        }
    }
}

/// A text as JSON has it between the quotes: with no more escaped than must be, with all that is not
/// ASCII, with every `/`, with both, and with the signs of HTML, as one program or another does.
fn as_json_writes(text: &str) -> [String; 5] {
    let quoted = Value::from(text).to_string();
    let least = quoted[1..quoted.len() - 1].to_string();
    let units = |c: char| c.encode_utf16(&mut [0; 2]).iter().map(|unit| format!("\\u{unit:04x}")).collect::<String>();
    let escaped = |which: fn(char) -> bool| least.chars().map(|c| if which(c) { units(c) } else { c.to_string() }).collect::<String>();
    let ascii = escaped(|c| !c.is_ascii());
    [ascii.replace('/', "\\/"), ascii, least.replace('/', "\\/"), escaped(|c| "<>&".contains(c)), least]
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
/// and shown. Two rules hold whatever a credential looks like:
///
/// - a value handed to the session goes, unless it is blank;
/// - what stands after a credential's name goes (`names_one`): from the sign after the name (`:`, `=`)
///   to the end of the line, and on to the end of the text when the value is not plainly over there.
///
/// Besides, by their looks: what begins as a known kind does, the sign-in part of a link, and what is
/// long and unbroken, a commit's id too. Honest words go with all this ("token: expired, sign in
/// again"), which is the price.
///
/// Everything is looked for in the words as they came, and only then taken out, all of it at once.
/// So no value that was handed over, however short, hides a name by being taken out of it, and
/// nothing taken out leaves a piece of what it overlaps.
///
/// Not found, when nobody handed it over: a short credential with no name before it on its line, one
/// that stands in a sentence after a name with no sign ("the token rosebud was refused"; `password`,
/// `Bearer` and `--key` need none), and one that is written another way.
/// And of a value on several lines whose first looks finished, the lines below that are not indented.
pub fn clean(text: &str, every: &[String]) -> String {
    clean_as(text, every, named_in)
}

/// The same without the names, for ekip's own sentences around words that were cleaned before.
pub fn clean_ours(text: &str, every: &[String]) -> String {
    clean_as(text, every, |_| Vec::new())
}

fn clean_as(text: &str, every: &[String], named: fn(&str) -> Vec<Place>) -> String {
    // one sign stands for each mark that is there already, so that no mark is read as words
    let signs = |text: &str| text.replace([HANDED_HERE, MASKED_HERE], " ").replace(CUT, &HANDED_HERE.to_string()).replace(MASKED, &MASKED_HERE.to_string());
    let (text, every) = (signs(text), every.iter().map(|v| signs(v)).collect::<Vec<_>>());
    let mut masked = named(&text);
    masked.extend(by_looks_in(&text));
    take_out(&text, handed_in(&text, &every, 1), masked).replace(HANDED_HERE, CUT).replace(MASKED_HERE, MASKED)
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

/// Every unbroken run of letters, digits and these signs.
fn runs<'a>(text: &'a str, signs: &'a str) -> impl Iterator<Item = Place> + 'a {
    let part = move |c: char| c.is_ascii_alphanumeric() || signs.contains(c);
    let mut at = 0;
    std::iter::from_fn(move || {
        let from = at + text[at..].find(part)?;
        at = from + text[from..].find(|c| !part(c)).unwrap_or(text.len() - from);
        Some((from, at))
    })
}

/// Where a text has what looks like a credential by itself.
fn by_looks_in(text: &str) -> Vec<Place> {
    let mut found = Vec::new();
    for (mut at, end) in runs(text, "-_.+/~") {
        // of a path it is only the folder or the file that does
        let piece = &text[at..end];
        let path = piece.contains('/') && (piece.starts_with(['/', '~', '.']) || piece.contains("//"));
        for name in piece.split(|c| path && c == '/') {
            if looks_like_one(name) {
                found.push((at, at + name.len()));
            }
            at += name.len() + 1;
        }
    }
    // the sign-in part of a link, or of an address with no `//`: up to the last `@` before a blank,
    // since a password may have an `@`, a `/` or a quote in it
    let mut at = 0;
    for word in text.split(char::is_whitespace) {
        if let Some(end) = word.rfind('@') {
            let from = ["//", "\\/\\/"].iter().filter_map(|s| word[..end].find(s).map(|n| n + s.len())).min();
            if let Some(from) = from.or(word[..end].contains(':').then_some(0)).filter(|from| *from < end) {
                found.push((at + from, at + end));
            }
        }
        at += word.len() + word_gap(&text[at + word.len()..]);
    }
    found
}

fn word_gap(rest: &str) -> usize {
    rest.chars().next().map_or(0, char::len_utf8)
}

/// Where a text has what its name says is a credential. Every name counts, also one that stands in
/// the value of another ("Bearer Bearer …").
pub(crate) fn named_in(text: &str) -> Vec<Place> {
    // what ekip itself writes before the words of a harness, and the protocol's own for one that is
    // signed out: only there, at the very beginning
    let ours = ["authenticate", "session/new", "session/prompt"].iter().find_map(|step| text.strip_prefix(step)?.strip_prefix(": the harness ")).map_or(0, |rest| {
        text.len() - rest.strip_prefix("is not signed in (Authentication required").unwrap_or(rest).len()
    });
    runs(text, "-_./").filter(|(from, to)| *from >= ours && names_one(&text[*from..*to])).filter_map(|(from, to)| value_after(text, from, to)).collect()
}

/// What stands after the name at `from..to`. None when that is nothing, or a sentence that goes on.
fn value_after(text: &str, from: usize, to: usize) -> Option<Place> {
    let (name, after) = (&text[from..to], &text[to..]);
    let line = &after[..after.find('\n').unwrap_or(after.len())];
    // the sign that follows, also after a bracket, a quote or a new line, but before any word
    let lead = &after[..after.find(|c: char| c.is_alphanumeric()).unwrap_or(after.len())];
    let sign = match lead.find([':', '=', '>']) {
        Some(at) => Some(at + 1),
        None if says_it_alone(name) => Some(0),
        // "the token was refused": what is said of it stays, up to a sign
        None if goes_on(line) => Some(line.find([':', '='])? + 1),
        None if line.trim().is_empty() || [".", ",", ";", ")", "]", "}", "\"", "'", "`"].contains(&line.trim()) => {
            // `name: API_TOKEN`, and the value on a line below that belongs to it
            after[line.len()..].strip_prefix('\n').filter(|next| next.starts_with([' ', '\t'])).map(|_| line.len())
        }
        None => Some(0),
    };
    let mut start = to + sign?;
    // the one word that stays: the scheme in the header of that name, when something follows it
    if ["authorization", "proxy-authorization"].iter().any(|n| name.eq_ignore_ascii_case(n)) && matches!(&text[to..start], ":" | "\":" | "':" | " :") {
        let value = text[start..].trim_start_matches([' ', '\t']);
        let word = &value[..value.find(char::is_whitespace).unwrap_or(value.len())];
        if is_scheme(word) && !value[word.len()..].lines().next().unwrap_or_default().trim().is_empty() {
            start = text.len() - value.len() + word.len();
        }
    }
    let value = text[start..].trim_start();
    let blank = &text[start..text.len() - value.len()];
    let length = if blank.contains('\n') { value.len() } else { length_of(value) };
    (length > 0).then(|| (text.len() - value.len(), text.len() - value.len() + length))
}

fn is_scheme(word: &str) -> bool {
    word.eq_ignore_ascii_case("bearer") || word.eq_ignore_ascii_case("basic")
}

/// Does a sentence go on after a name: a space and an ordinary word in small letters?
fn goes_on(line: &str) -> bool {
    let word = line.strip_prefix(['"', '\'', '`']).unwrap_or(line).strip_prefix(' ').unwrap_or_default().split(char::is_whitespace).next().unwrap_or_default();
    let word = word.trim_end_matches(['.', ',', ';', ':', '!', '?']);
    word.starts_with(|c: char| c.is_ascii_lowercase()) && word.chars().all(|c| c.is_ascii_lowercase() || c == '\'')
}

/// How far a value goes: to the end of its line, with the indented lines below that belong to it.
/// When the line does not plainly end it (nothing but signs on it, an open quote or bracket, a sign that says more follows, a
/// scheme with nothing after it), all that is left goes.
fn length_of(value: &str) -> usize {
    let mut end = value.find('\n').unwrap_or(value.len());
    let line = value[..end].trim();
    let count = |signs: &str| line.chars().filter(|c| signs.contains(*c)).count();
    let open = !line.contains(char::is_alphanumeric) || ["\"", "'", "`"].iter().any(|q| count(q) % 2 == 1) || count("([{") > count(")]}") || line.starts_with(['|', '>']) || line.ends_with(['\\', '|', '>', ',', '+', '-', '&', '=', ':']) || line.contains("<<") || line.contains("-----BEGIN") || is_scheme(line.trim_matches(|c: char| !c.is_alphanumeric()));
    if open {
        return value.trim_end().len();
    }
    while let Some(next) = value[end..].strip_prefix('\n').filter(|next| next.starts_with(char::is_whitespace)) {
        end += 1 + next.find('\n').unwrap_or(next.len());
    }
    value[..end].trim_end().len()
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
            "session/prompt: the harness answered with error -32603: Internal error: The model 'us.anthropic.claude-sonnet-4-5-20250929-v1' is not available on your plan",
            "exit status: 3: cannot open /srv/ada/projects/a-long-name-of-a-folder/src/lib.rs:12",
            "session/new: the harness answered with error -32603: no such file",
            "authenticate: the harness did not answer in time",
            "session/new: the harness is not signed in (Authentication required: run codex and sign in)",
            "rate limited: 4000 tokens a minute",
            "OAuth token has expired. Please obtain a new token",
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
        let said = clean("tiny777, tiny77[9 bytes more], second line, abc and 4711 for ada", &handed.every);
        assert_eq!(said, format!("{CUT}, {CUT}[9 bytes more], {CUT}, {CUT} and {CUT} for {CUT}"), "in JSON whatever the member is called");
        // as a program quotes it, over a line's end, and one word of several
        let mut handed = Handed::default();
        handed.add(b"a\"b\\c\n");
        handed.add(b"machine example.org login ada password 'rose bud'\n");
        assert_eq!(clean("got \"a\\\"b\\\\c\" for rose", &handed.every), format!("got \"{CUT}\" for {CUT}"));
        // values that overlap, and one that is in the mark itself
        let every = ["abX", "Xyz123", "a", "credential"].map(String::from);
        assert_eq!(clean("-abXyz123- a", &every), format!("-{CUT}- {CUT}"));
    }

    /// Each form a stored secret is looked for in: what is kept, and what a program prints of it.
    #[test]
    fn a_secret_goes_in_every_form_a_program_may_print() {
        for (kept, printed) in [
            // plain text: the whole, a line, a word, of any length
            (" Q7 \n", &["Q7"][..]),
            ("Q", &["Q"]),
            ("Q 7\r\n\r\n Z \n", &["Q 7", "Z", "Q"]),
            ("machine h login ada password Q7", &["Q7"]),
            (concat!("N=Q7\nURL=https:", "//ada:Z9@h/x"), &["Q7", "Z9", "N=Q7"]),
            ("Q\"7\\Z", &["Q\"7\\Z", "Q\\\"7\\\\Z"]),
            ("12345678901234567890123", &["12345678901234567890123"]),
            // JSON: a text at the root, as it is, as it is kept and as others write it
            ("\"Q7z\"", &["Q7z", "\"Q7z\""]),
            ("\u{feff}\"Q7z\"", &["Q7z"]),
            ("\"\\u0051/\\\"é<\"", &["Q/\"é<", "\\u0051/\\\"é<", "Q/\\\"é<", "Q/\\\"\\u00e9<", "Q\\/\\\"é<", "Q\\/\\\"\\u00e9<", "Q/\\\"é\\u003c"]),
            ("\" Q7 \"", &["Q7", " Q7 "]),
            ("[\"😀Q\"]", &["\\ud83d\\ude00Q", "😀Q"]),
            // wherever it stands, in a member called anything, also the first of two of one name
            ("{\"a\":[{\"b\":\"Q\"},[\"Z\"]],\"n\":null}", &["Q", "Z"]),
            ("{\"a\":\"Q7\",\"a\":\"Z9\"}", &["Q7", "Z9"]),
            ("{\"a\" : \"Q\\\\\", \"b\":\"Z\"}", &["Q\\", "Z"]),
            ("{\"key\":\"QA\\nZB\\n\"}", &["QA\nZB", "QA", "ZB", "QA\\nZB\\n"]),
            // a number as written, and as it is read
            ("{\"id\":12345678901234567890123}", &["12345678901234567890123", "1.2345678901234568e22", "1.2345678901234568e+22"]),
            ("[7]", &["7"]),
            ("[-7.50e3, 1.0]", &["-7.50e3", "-7500", "1.0"]),
            ("{\"n\":1e999,\"k\":\"Q7\"}", &["1e999", "Q7"]),
            // one document after another, and one that is not quite JSON
            ("{\"k\":\"Q7\"}\n{\"k\":\"Z9\"}", &["Q7", "Z9"]),
            ("{\"k\":\"Q7\", // mine\n}", &["Q7"]),
            ("{\"k\":\"Q7", &["Q7"]),
        ] {
            let mut handed = Handed::default();
            handed.add(kept.as_bytes());
            for one in printed {
                assert_eq!(clean(&format!("<{one}>"), &handed.every), format!("<{CUT}>"), "{kept:?} printed as {one:?}: {:?}", handed.every);
            }
        }
        // said plainly: a member's name is no value, and JSON in a text of JSON is one text
        let mut handed = Handed::default();
        handed.add(br#"{"name":"x9","in":"{\"k\":\"Q7\"}"}"#);
        assert_eq!(clean("name Q7", &handed.every), "name Q7");
        assert_eq!(clean("{\"k\":\"Q7\"}", &handed.every), CUT);
        // whatever is kept, collecting comes to an end, and the whole of it goes
        let signs = ["\"", "\\", "{", "}", "[", ":", ",", "-", "1", "e", ".", " ", "\n", "é", "Q"];
        for n in 0..signs.len().pow(4) {
            let kept: String = (0..4).map(|at| signs[n / signs.len().pow(at) % signs.len()]).collect();
            let every = forms(&kept);
            assert!(kept.trim().is_empty() || clean(&kept, &every).trim() == CUT, "{kept:?} {every:?}");
        }
        for broken in [&b"\xff\xfeQ"[..], b"\"\xff", b"\"\\ud800\"", b""] {
            Handed::default().add(broken);
        }
    }

    /// A value handed over that stands in a name, in a mark, in another value or across the end of one
    /// hides nothing: what is named goes whole, and so does every value.
    #[test]
    fn no_value_handed_over_hides_a_credential_from_its_name() {
        assert_eq!(clean("password=rosebud Bearer violet", &["a".into()]), format!("p{CUT}ssword={MASKED}"));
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

    /// The rule for names: what is left does not depend on what the credential looks like. Each of
    /// these once was, or could be, taken for something else than a value.
    #[test]
    fn a_value_after_a_name_goes_whatever_it_looks_like() {
        let values = [
            "bAsIc retrying", "basic x", "BEARER y", "Bearer", "basic", "rosebud", "x", "0", "true", "null", "error", "the", "is", "none", "***", "!,;)]}x", "p@ss", "=x", ":x", ">x", "a=b", "a:b c:d", "'two words'",
            "\"two words\"", "\"a\\\"b\"", "\\\"abc\\\"", "correct horse battery", "{\"a\": 1}", "[1, 2]", "(x)", "it's", "a,b", "token", "password", "password=", "key: v", "https://x.example/y", "/srv/x", "-x", "--x y", "é", "日本", "\u{1b}[1mx", "x\u{1}y", "x\u{2}y", "x\ty", "x\ry",
            "ekip-stand-in-0f0e", "[3 bytes more]", "authentication_error", "session/prompt", CUT, MASKED,
        ];
        let names = ["password", "PASSWORD", "DB_PASS", "pgpass", "MY_PASSWORD_2", "token", "tokenValue", "accessToken", "api_key", "x-api-key", "apikey", "client.secret", "passphrase", "passwd", "pwd", "PIN", "otp", "credential", "creds", "cookie", "Set-Cookie", "jwt", "session_id", "bearer", "password_error", "token_failure", "key_exception", "conf/token", "token/", "password/new", "Authorization", "authorization", "X-Auth", "--key", "--password"];
        let signs = [":", ": ", "=", " = ", "\":", "\": ", "\\\": ", "' => ", ":=", "]=", "[0]=", " -> ", "\t= ", "\n  : ", ">", " (db): ", "%3D: ", "\u{1b}[0m=", " for ada: ", " of the day = ", ":\n", ":\n  "];
        for name in names {
            for sign in signs {
                for value in values {
                    let said = format!("no luck {name}{sign}{value}");
                    let left = clean(&said, &[]);
                    let kept = left.strip_suffix(MASKED).or_else(|| left.strip_suffix(CUT));
                    let begins = &said[..said.len() - value.len()];
                    // nothing after the sign is left, or, in the header of that name only, the scheme
                    let scheme = name.eq_ignore_ascii_case("authorization") && [":", "\":"].contains(&sign.trim_end_matches(' ')) && is_scheme(value.split(' ').next().unwrap()) && value.contains(' ');
                    assert!(kept.is_some_and(|kept| begins.starts_with(kept) || (scheme && kept.trim_end() == format!("{begins}{}", value.split(' ').next().unwrap()))), "{said:?} -> {left:?}");
                    assert_eq!(clean(&left, &[]), left, "a second time changes nothing");
                }
            }
        }
        // and with no sign at all after the names that need none
        for name in ["password", "Password", "passphrase", "Bearer", "BEARER", "basic", "Basic", "--token", "-key"] {
            for value in values.into_iter().filter(|v| !v.starts_with([':', '=', '>'])) {
                let left = clean(&format!("no luck {name} {value}"), &[]);
                assert!([MASKED, CUT].iter().any(|mark| left == format!("no luck {name} {mark}")), "{name} {value:?} -> {left:?}");
            }
        }
    }

    /// A value that goes on below its line goes to its end, and what follows a finished one stays.
    #[test]
    fn a_value_on_several_lines_goes_whole() {
        for said in [
            "password: \"QX\nQY\"", "password: 'QX\n\nQY'", "key: |\n  QX\n\n  QY", "key: |2\nQX", "key: >-\n  QX", "keys:\n- QX\n- QY", "keys: [\n\"QX\",\n\"QY\"\n]", "token: QX \\\nQY", "secret = \"\"\"\nQX\n\"\"\"",
            "Cookie: QX=1;\n\tQY=2", concat!("key: -----BEGIN ", "PRIVATE KEY-----\nQX\nQY"), "password=$(cat <<EOF\nQX\nEOF\n)", "Authorization: Bearer\nQX", "Bearer\nQX", "password\nQX", "password;\nQX", "token: ***\nQX", "PASSx=QX", "- name: DB_TOKEN\n  value: QX", "\"name\": \"API_TOKEN\",\n\"value\": \"QX\"", "<token>\nQX\n</token>",
            "{\"name\":\"API_TOKEN\",\"value\":\"QX\"}", "user[password]=QX&b=1", "?api%5Fkey=QX&x=QY", "password%3DQX", "token \"QX\"", "token (QX)", "token ' QX", "token\tQX", "token | QX", "token,QX", "token QXy9", "token for ada: QX", "Basic Bearer QX", "password=token=QX",
        ] {
            let left = clean(said, &[]);
            assert!(!left.contains('Q') && left.contains(MASKED), "{said:?} -> {left:?}");
        }
        // and the words ekip begins with are its own only where it writes them
        for said in ["authenticate: QX", "session/new: QX", "no: authenticate: the harness QX", "Authentication required: QX", "session/new: the harness is not signed in (Authentication required: token=QX)"] {
            assert!(!clean(said, &[]).contains('Q'), "{said}");
        }
        assert_eq!(clean("token: abc\nthe reason\n", &[]), format!("token: {MASKED}\nthe reason\n"));
        assert_eq!(clean("bad token\nthe reason", &[]), "bad token\nthe reason");
    }

    #[test]
    fn the_sign_in_part_of_a_link_goes_whatever_is_in_it() {
        for pair in ["ada:QX", "ada:Q/X", "ada:Q@X", "ada:Q'X", "ada:Q\"X", "QX", "Q/X", ":QX", "ada:token=Q@X"] {
            for said in [format!("no https:{}{pair}@example.com/x here", "//"), format!("no https:\\/\\/{pair}@example.com here"), format!("(postgres:{}{pair}@db)", "//")] {
                let left = clean(&said, &[]);
                assert!(!left.contains(['Q', 'X']), "{said} -> {left}");
            }
        }
        assert!(!clean("curl -u ada:QX@example.com", &[]).contains('Q'));
    }

    /// Texts put together at random from names, signs and pieces that mean something to the scan. A
    /// credential after a name goes when a sign, or for `password` and `Bearer` a blank, stands between
    /// them on the line; and a value handed over goes from anywhere.
    #[test]
    fn nothing_put_together_at_random_gets_a_credential_through() {
        let mut seed = 11u64;
        let mut pick = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        let names = ["password", "token", "api_key", "secret", "Bearer", "Authorization", "cookie", "PASS", "session", "authentication", "--key"];
        let glue = [
            "", " ", "  ", "\n", "\n  ", ":", "=", ": ", " = ", "\"", "'", "`", "\\", "(", ")", "[", "]", "{", "}", ",", ";", ".", "/", "-", "_", "%", "&", "?", "@", "#", "|", ">", "<", "\t", "\r", "\u{1}", "\u{2}", "é", "basic ", "Bearer ", " is ", " the ", "x", "0", "*", "$",
            "+", "~", "!", "[3 bytes more]", "://", "\u{a0}", "\u{200b}",
        ];
        for _ in 0..60_000 {
            let name = names[pick(names.len())];
            let mut some = |n: usize| (0..pick(n)).map(|_| glue[pick(glue.len())]).collect::<String>();
            let (before, between, after) = (some(3), some(5), some(3));
            let needs = if ["password", "Bearer"].contains(&name) { [':', '=', ' ', '\t'].as_slice() } else { [':', '='].as_slice() };
            let said = format!("{before}{name}{between}QXJ{after}");
            if !between.contains('\n') && between.contains(needs) {
                let left = clean(&said, &[]);
                assert!(!left.contains("QXJ"), "{said:?} -> {left:?}");
            }
            let mut words = |n: usize| (0..1 + pick(n)).map(|_| if pick(5) == 0 { names[pick(names.len())] } else { glue[pick(glue.len())] }).collect::<String>();
            let (text, every) = (words(14), [words(1), words(2), words(4)]);
            let left = clean(&text, &every).replace(CUT, "\u{3}").replace(MASKED, "\u{3}");
            for value in every.iter().map(|v| v.replace([HANDED_HERE, MASKED_HERE], " ")).filter(|v| !v.trim().is_empty()) {
                assert!(!left.contains(&value), "{text:?} {every:?} -> {left:?}");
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
