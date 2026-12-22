//! Generated checks for the event envelope's canonical form and derived identity.
use kernel::event::{event_id, Draft};
use kernel::{At, Body, Event, Identity, Verdict, KERNEL_SPACE};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, .. ProptestConfig::default() })]

    #[test]
    fn signed_events_survive_json_round_trip_and_keep_their_canonical_id(
        at_ms in 0u64..=kernel::event::MAX_SAFE,
        counter in any::<u32>(),
        text in ".{0,256}",
        tags in prop::collection::vec(
            ".{0,32}".prop_filter("valid labels", |s| kernel::event::label_ok(s, kernel::event::TAG_MAX)),
            0..8,
        ),
        weight in prop::option::of(-1_000_000i64..=1_000_000),
        verdict in prop::option::of(prop_oneof![Just(Verdict::Holds), Just(Verdict::Fails)]),
    ) {
        let who = Identity::from_seed([7; 32]);
        let event = Event::sign(&who, Draft {
            at: At(at_ms, counter), via: None, space: KERNEL_SPACE.into(), prev: None,
            refs: vec![], tags, weight, verdict, body: Body::Text(text),
        });
        let canonical = event.canonical();
        prop_assert_eq!(event.id.as_str(), event_id(&canonical));
        prop_assert!(event.verify().is_ok());
        let json = serde_json::to_string(&event).unwrap();
        let decoded: Event = serde_json::from_str(&json).unwrap();
        prop_assert_eq!(decoded.canonical(), canonical);
        prop_assert!(decoded.verify().is_ok());
    }
}
