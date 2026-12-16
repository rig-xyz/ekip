//! The envelope: its fields, its canonical form, its hash and its two signatures.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

/// The one space whose bodies the kernel reads: its own records.
pub const KERNEL_SPACE: &str = "kernel";

/// Integers in the canonical form stay below 2^53 so that a reader using doubles sees them exactly.
pub const MAX_SAFE: u64 = (1 << 53) - 1;

/// How far ahead of this node's wall clock another writer's clock may be and still move this
/// node's clock forward. Beyond it the event is read like any other and sorts where its clock
/// puts it, but nobody's clock follows it.
pub const CLOCK_AHEAD_MS: u64 = 5 * 60 * 1000;

/// A tag is at most this many bytes.
pub const TAG_MAX: usize = 128;

/// Short text that ends up beside other text, in a digest or on a screen: a tag, the name of a
/// space. It holds no control character and no line or paragraph separator, and it has a
/// length limit, so that it cannot start a line of its own wherever it is shown.
pub fn label_ok(s: &str, max: usize) -> bool {
    s.len() <= max && !s.chars().any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
}

// Every hash and every signature is made over a short tag, a zero byte, then the data, so that
// the same bytes can never be read as two kinds of thing.
const TAG_EVENT: &[u8] = b"event\0";
const TAG_BLOB: &[u8] = b"blob\0";
const TAG_SIG: &[u8] = b"sig\0";
const TAG_STAMP: &[u8] = b"stamp\0";

fn tagged(tag: &[u8], data: &[u8]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hasher.update(tag);
    hasher.update(data);
    hasher.finalize()
}

fn with_tag(tag: &[u8], data: &[u8]) -> Vec<u8> {
    [tag, data].concat()
}

/// The id of an event: the hash of `event`, a zero byte, and its canonical form.
pub fn event_id(canonical: &str) -> String {
    tagged(TAG_EVENT, canonical.as_bytes()).to_hex().to_string()
}

/// The hash a blob is stored under: the hash of `blob`, a zero byte, and its bytes.
pub fn blob_id(bytes: &[u8]) -> String {
    tagged(TAG_BLOB, bytes).to_hex().to_string()
}

/// Hybrid logical clock: wall milliseconds, then a counter. The writer id (`by`) breaks ties.
/// Written as `[ms, counter]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct At(pub u64, pub u32);

impl At {
    /// The next clock value after `self`, given the wall clock now. A clock never wraps: when
    /// the counter is used up the milliseconds move forward by one, and at the very end of the
    /// range there is no next value.
    pub fn tick(self, wall_ms: u64) -> Option<At> {
        let next = if wall_ms > self.0 {
            At(wall_ms, 0)
        } else if self.1 < u32::MAX {
            At(self.0, self.1 + 1)
        } else {
            At(self.0.checked_add(1)?, 0)
        };
        (next.0 <= MAX_SAFE).then_some(next)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlobRef {
    pub blob: String,
}

/// Free text held in the line, or the hash of bytes held in the blob store.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Body {
    Text(String),
    Blob(BlobRef),
}

impl Body {
    pub fn blob(&self) -> Option<&str> {
        match self {
            Body::Blob(b) => Some(&b.blob),
            Body::Text(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Holds,
    Fails,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Person,
    Admitted,
    Internal,
    Outside,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Person => "person",
            Origin::Admitted => "admitted",
            Origin::Internal => "internal",
            Origin::Outside => "outside",
        }
    }
    pub fn parse(s: &str) -> Option<Origin> {
        [Origin::Person, Origin::Admitted, Origin::Internal, Origin::Outside].into_iter().find(|o| o.as_str() == s)
    }
}

/// What the writer wrote and signed. `id` and `sig` are derived from the other fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: String,
    pub at: At,
    pub by: String,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(rename = "in")]
    pub space: String,
    /// The id of this writer's previous event. Absent on its first.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub prev: Option<String>,
    pub refs: Vec<String>,
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub weight: Option<i64>,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    pub body: Body,
    pub sig: String,
}

/// What the kernel adds, signed by the node and never by the writer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stamp {
    pub node: String,
    pub origin: Origin,
    pub tainted: bool,
    pub sig: String,
}

/// One line of a writer's file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    pub event: Event,
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub stamp: Option<Stamp>,
}

/// The writer's fields before they are hashed and signed.
#[derive(Clone, Debug)]
pub struct Draft {
    pub at: At,
    pub via: Option<String>,
    pub space: String,
    pub prev: Option<String>,
    pub refs: Vec<String>,
    pub tags: Vec<String>,
    pub weight: Option<i64>,
    pub verdict: Option<Verdict>,
    pub body: Body,
}

/// For optional members: present means a value. `null` is not a way to say "absent", so that
/// two readers never disagree about a line that carries one.
pub fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

fn quoted(s: &str) -> String {
    // serde_json escapes exactly as RFC 8785 asks: \" \\ \b \f \n \r \t, other controls as
    // \u00xx in lower case, everything else as its UTF-8 bytes.
    serde_json::to_string(s).expect("a string always serialises")
}

fn list(items: &[String]) -> String {
    format!("[{}]", items.iter().map(|s| quoted(s)).collect::<Vec<_>>().join(","))
}

impl Event {
    /// The bytes that are hashed: the writer's fields as one JSON object, keys in ascending
    /// order, no whitespace, absent optional fields left out.
    pub fn canonical(&self) -> String {
        let body = match &self.body {
            Body::Text(t) => quoted(t),
            Body::Blob(b) => format!("{{\"blob\":{}}}", quoted(&b.blob)),
        };
        let mut out = format!("{{\"at\":[{},{}],\"body\":{},\"by\":{},\"in\":{}", self.at.0, self.at.1, body, quoted(&self.by), quoted(&self.space));
        if let Some(p) = &self.prev {
            out += &format!(",\"prev\":{}", quoted(p));
        }
        out += &format!(",\"refs\":{},\"tags\":{}", list(&self.refs), list(&self.tags));
        if let Some(v) = self.verdict {
            out += if v == Verdict::Holds { ",\"verdict\":\"holds\"" } else { ",\"verdict\":\"fails\"" };
        }
        if let Some(v) = &self.via {
            out += &format!(",\"via\":{}", quoted(v));
        }
        if let Some(w) = self.weight {
            out += &format!(",\"weight\":{w}");
        }
        out.push('}');
        out
    }

    /// Hash and sign a draft as `who`.
    pub fn sign(who: &Identity, d: Draft) -> Event {
        let mut e = Event {
            id: String::new(),
            at: d.at,
            by: who.id(),
            via: d.via,
            space: d.space,
            prev: d.prev,
            refs: d.refs,
            tags: d.tags,
            weight: d.weight,
            verdict: d.verdict,
            body: d.body,
            sig: String::new(),
        };
        let hash = tagged(TAG_EVENT, e.canonical().as_bytes());
        e.id = hash.to_hex().to_string();
        e.sig = who.sign(&with_tag(TAG_SIG, hash.as_bytes()));
        e
    }

    /// Shape, hash and signature. Says nothing about whether the writer was allowed to write it.
    pub fn verify(&self) -> std::result::Result<(), &'static str> {
        let mut hashes = vec![self.id.as_str(), self.by.as_str()];
        hashes.extend(self.via.as_deref());
        hashes.extend(self.prev.as_deref());
        hashes.extend(self.refs.iter().map(String::as_str));
        hashes.extend(self.body.blob());
        if !hashes.into_iter().all(is_hash) || !(self.space == KERNEL_SPACE || is_hash(&self.space)) {
            return Err("shape");
        }
        if self.at.0 > MAX_SAFE || self.weight.is_some_and(|w| w.unsigned_abs() > MAX_SAFE) {
            return Err("number out of range");
        }
        if !self.tags.iter().all(|t| label_ok(t, TAG_MAX)) {
            return Err("a tag holds a control character or is too long");
        }
        let hash = tagged(TAG_EVENT, self.canonical().as_bytes());
        if hash.to_hex().as_str() != self.id {
            return Err("id is not the hash of the fields");
        }
        if !verify(&self.by, &with_tag(TAG_SIG, hash.as_bytes()), &self.sig) {
            return Err("signature");
        }
        Ok(())
    }
}

impl Stamp {
    /// The bytes a node signs: `stamp`, a zero byte, and the stamp's fields with the event's id.
    pub fn message(id: &str, node: &str, origin: Origin, tainted: bool) -> Vec<u8> {
        let fields = format!("{{\"id\":{},\"node\":{},\"origin\":\"{}\",\"tainted\":{}}}", quoted(id), quoted(node), origin.as_str(), tainted);
        with_tag(TAG_STAMP, fields.as_bytes())
    }

    pub fn sign(node: &Identity, id: &str, origin: Origin, tainted: bool) -> Stamp {
        let name = node.id();
        let sig = node.sign(&Stamp::message(id, &name, origin, tainted));
        Stamp { node: name, origin, tainted, sig }
    }

    /// True when the named node signed exactly this origin and taint for exactly this event.
    pub fn verify(&self, id: &str) -> bool {
        is_hash(&self.node) && verify(&self.node, &Stamp::message(id, &self.node, self.origin, self.tainted), &self.sig)
    }
}

/// A key pair. The public key, in hex, is the identity.
#[derive(Clone)]
pub struct Identity(SigningKey);

impl Identity {
    pub fn generate() -> Identity {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).expect("the operating system provides randomness");
        Identity(SigningKey::from_bytes(&seed))
    }
    pub fn from_seed(seed: [u8; 32]) -> Identity {
        Identity(SigningKey::from_bytes(&seed))
    }
    pub fn from_hex(seed: &str) -> Option<Identity> {
        Some(Identity::from_seed(unhex(seed.trim())?.try_into().ok()?))
    }
    pub fn seed_hex(&self) -> String {
        hex(&self.0.to_bytes())
    }
    pub fn id(&self) -> String {
        hex(self.0.verifying_key().as_bytes())
    }
    pub fn sign(&self, message: &[u8]) -> String {
        hex(&self.0.sign(message).to_bytes())
    }
}

pub fn verify(key: &str, message: &[u8], sig: &str) -> bool {
    let (Some(key), Some(sig)) = (unhex(key), unhex(sig)) else { return false };
    let (Ok(key), Ok(sig)) = (<[u8; 32]>::try_from(key), <[u8; 64]>::try_from(sig)) else { return false };
    let Ok(key) = VerifyingKey::from_bytes(&key) else { return false };
    key.verify_strict(message, &Signature::from_bytes(&sig)).is_ok()
}

/// 64 lower-case hex digits: a hash or a public key.
pub fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}
