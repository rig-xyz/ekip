//! Golden vectors: the exact bytes that are hashed, the hash, and the signatures. A second
//! reader that reproduces these reads the format.

use kernel::event::{blob_id, event_id, hex, unhex, verify, BlobRef, Draft};
use kernel::{At, Body, Event, Identity, Line, Origin, Stamp, Verdict};

fn writer() -> Identity {
    Identity::from_seed([7u8; 32])
}

fn node() -> Identity {
    Identity::from_seed([9u8; 32])
}

fn first() -> Event {
    Event::sign(
        &writer(),
        Draft {
            at: At(1764770000000, 3),
            via: Some("cd".repeat(32)),
            space: "ab".repeat(32),
            prev: None,
            refs: vec!["ef".repeat(32)],
            tags: vec!["note".into(), "été".into()],
            weight: None,
            verdict: None,
            body: Body::Text("one\n\"two\"\t\\ \u{1} \u{7f} é ✓".into()),
        },
    )
}

fn second() -> Event {
    Event::sign(
        &writer(),
        Draft {
            at: At(1764770000001, 0),
            via: None,
            space: "kernel".into(),
            prev: Some("12".repeat(32)),
            refs: vec![],
            tags: vec![],
            weight: Some(-5),
            verdict: Some(Verdict::Fails),
            body: Body::Blob(BlobRef { blob: "01".repeat(32) }),
        },
    )
}

/// The primitives are the published ones: these values come from the BLAKE3 test vectors and
/// from RFC 8032, section 7.1, test 1.
#[test]
fn primitives_are_the_standard_ones() {
    assert_eq!(blake3::hash(b"").to_hex().as_str(), "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262");
    let seed = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    let rfc = Identity::from_hex(seed).unwrap();
    assert_eq!(rfc.id(), "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    assert_eq!(
        rfc.sign(b""),
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    );
}

/// Each use of a hash or a signature is over a tag, a zero byte, then the data.
#[test]
fn every_hash_and_signature_has_its_own_tag() {
    let tagged = |tag: &[u8], data: &[u8]| blake3::hash(&[tag, data].concat()).to_hex().to_string();
    assert_eq!(event_id(CANONICAL_1), tagged(b"event\0", CANONICAL_1.as_bytes()));
    assert_eq!(blob_id(b"some bytes"), tagged(b"blob\0", b"some bytes"));
    assert_eq!(blob_id(b""), BLOB_OF_NOTHING);
    // the same bytes as an event and as a blob are two different things
    assert_ne!(blob_id(CANONICAL_1.as_bytes()), event_id(CANONICAL_1));
    // an event's signature is over "sig", a zero byte, and the 32 bytes of its id
    let id_bytes = unhex(ID_1).unwrap();
    assert!(verify(WRITER, &[b"sig\0".as_slice(), &id_bytes].concat(), SIG_1));
    assert!(!verify(WRITER, &id_bytes, SIG_1), "not over the bare id");
    assert!(!verify(WRITER, &[b"stamp\0".as_slice(), &id_bytes].concat(), SIG_1));
    // a stamp's signature is over "stamp", a zero byte, and its fields
    assert!(verify(NODE, &[b"stamp\0".as_slice(), STAMP_FIELDS.as_bytes()].concat(), STAMP_SIG));
    assert!(!verify(NODE, STAMP_FIELDS.as_bytes(), STAMP_SIG), "not over the bare fields");
}

#[test]
fn canonical_form() {
    assert_eq!(writer().id(), WRITER);
    assert_eq!(first().canonical(), CANONICAL_1);
    assert_eq!(second().canonical(), CANONICAL_2);
}

#[test]
fn id_is_the_hash_of_the_canonical_form() {
    assert_eq!(first().id, ID_1);
    assert_eq!(first().id, event_id(CANONICAL_1));
    assert_eq!(second().id, ID_2);
}

#[test]
fn signatures() {
    assert_eq!(first().sig, SIG_1);
    assert_eq!(second().sig, SIG_2);
    assert_eq!(first().verify(), Ok(()));
    assert_eq!(second().verify(), Ok(()));
}

#[test]
fn stamp_is_signed_by_the_node_over_its_own_canonical_form() {
    let stamp = Stamp::sign(&node(), ID_1, Origin::Internal, true);
    assert_eq!(stamp.node, NODE);
    assert_eq!(stamp.sig, STAMP_SIG);
    assert_eq!(Stamp::message(ID_1, NODE, Origin::Internal, true), [b"stamp\0".as_slice(), STAMP_FIELDS.as_bytes()].concat());
    assert!(stamp.verify(ID_1));
    assert!(!stamp.verify(ID_2), "a stamp belongs to one event");
}

#[test]
fn a_line_reads_back_to_the_same_event() {
    let line = Line { event: first(), stamp: Some(Stamp::sign(&node(), ID_1, Origin::Internal, true)) };
    let text = serde_json::to_string(&line).unwrap();
    assert_eq!(text, LINE_1);
    assert_eq!(serde_json::from_str::<Line>(&text).unwrap(), line);
    // key order and spacing in the line do not matter: the canonical form is recomputed
    let respaced = text.replacen("{\"event\":{", "{ \"event\" : { ", 1);
    assert_eq!(serde_json::from_str::<Line>(&respaced).unwrap().event.verify(), Ok(()));
}

#[test]
fn any_changed_field_changes_the_id() {
    let base = first();
    let mut changed = vec![base.clone(); 8];
    changed[7].prev = Some("12".repeat(32));
    changed[0].at = At(base.at.0, base.at.1 + 1);
    changed[1].via = None;
    changed[2].space = "ac".repeat(32);
    changed[3].refs.clear();
    changed[4].tags.reverse();
    changed[5].weight = Some(0);
    changed[6].body = Body::Text("other".into());
    for e in changed {
        assert_ne!(event_id(&e.canonical()), base.id);
        assert!(e.verify().is_err());
    }
}

#[test]
fn hex_is_lower_case() {
    assert_eq!(hex(&[0x00, 0xab, 0xff]), "00abff");
    assert!(unhex("00ABFF").is_none());
}

const WRITER: &str = "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c";
const NODE: &str = "fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618";
const CANONICAL_1: &str = "{\"at\":[1764770000000,3],\"body\":\"one\\n\\\"two\\\"\\t\\\\ \\u0001 \u{7f} é ✓\",\"by\":\"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c\",\"in\":\"abababababababababababababababababababababababababababababababab\",\"refs\":[\"efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef\"],\"tags\":[\"note\",\"été\"],\"via\":\"cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd\"}";
const CANONICAL_2: &str = "{\"at\":[1764770000001,0],\"body\":{\"blob\":\"0101010101010101010101010101010101010101010101010101010101010101\"},\"by\":\"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c\",\"in\":\"kernel\",\"prev\":\"1212121212121212121212121212121212121212121212121212121212121212\",\"refs\":[],\"tags\":[],\"verdict\":\"fails\",\"weight\":-5}";
const ID_1: &str = "9c52fe8a29ae398a05db35579deeb087847e778cd0f4fbe5fe871d6ee5202f37";
const ID_2: &str = "099b836fc58036f8e320f7ddb3d87515d8091ccdfb0dc8a5ef07efe6cda1c730";
const SIG_1: &str = "7d9ad3f31b78e634ccde4a065ecc8b8794b22bfa87ea7fa465ee982ad4d27ee530a19968999a6d76645da107041f534f01f134a4c30f1d0d783ca29f8fd3ef0c";
const SIG_2: &str = "de13824c5525742632af2e7dd1bea8860a02de378ad70c3b0719afb5030e27b03a8c9532d466a45ab58f17dcd0217dbf8ff13d6884ab643b8d9abd2184815f01";
const STAMP_FIELDS: &str = "{\"id\":\"9c52fe8a29ae398a05db35579deeb087847e778cd0f4fbe5fe871d6ee5202f37\",\"node\":\"fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618\",\"origin\":\"internal\",\"tainted\":true}";
const BLOB_OF_NOTHING: &str = "953cf33a1d91a0c4f258950a9da2b99480e1e7e67c2217806d63b5d0b72dfb8f";
const STAMP_SIG: &str = "d6554ad528b726adc2fe9396238bf726a8c7c10e029a2da763f1c596307144556157f26079d099d422df7257d096881d5ff041e3b0aa0276003874ca3a52a60a";
const LINE_1: &str = "{\"event\":{\"id\":\"9c52fe8a29ae398a05db35579deeb087847e778cd0f4fbe5fe871d6ee5202f37\",\"at\":[1764770000000,3],\"by\":\"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c\",\"via\":\"cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd\",\"in\":\"abababababababababababababababababababababababababababababababab\",\"refs\":[\"efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef\"],\"tags\":[\"note\",\"été\"],\"body\":\"one\\n\\\"two\\\"\\t\\\\ \\u0001 \u{7f} é ✓\",\"sig\":\"7d9ad3f31b78e634ccde4a065ecc8b8794b22bfa87ea7fa465ee982ad4d27ee530a19968999a6d76645da107041f534f01f134a4c30f1d0d783ca29f8fd3ef0c\"},\"stamp\":{\"node\":\"fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618\",\"origin\":\"internal\",\"tainted\":true,\"sig\":\"d6554ad528b726adc2fe9396238bf726a8c7c10e029a2da763f1c596307144556157f26079d099d422df7257d096881d5ff041e3b0aa0276003874ca3a52a60a\"}}";
