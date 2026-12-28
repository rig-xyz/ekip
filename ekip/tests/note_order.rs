//! What a node noted is told before the next message is answered, also when that message was
//! already waiting: whoever asks the node something after the fact has been told of it.

mod common;

use common::*;
use kernel::node::{Note, Options};
use kernel::serve::{Serving, Start};
use kernel::{Kernel, Setup};
use std::collections::BTreeMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

#[test]
fn a_note_is_told_before_a_message_that_was_already_waiting_is_answered() {
    let dir = folder("note-order");
    drop(Kernel::init_with(&dir, "ada", Setup { clock: Box::new(|| 1_000_000), state: None }).unwrap());
    let told = Arc::new(Mutex::new(Vec::new()));
    let keep = told.clone();
    let on_note: kernel::serve::Told = Box::new(move |note| keep.lock().unwrap().push(note.to_string()));
    let options = Options { habitats: Some(dir.join("habitats")), ..Options::default() };
    let serving = Serving::start(&dir, Start { clock: Arc::new(|| 1_000_000), state: None, options, bodies: BTreeMap::new(), on_note: Some(on_note) }).unwrap();

    let (busy, is_busy) = mpsc::channel();
    let (asking, is_asked) = mpsc::channel::<()>();
    std::thread::scope(|s| {
        s.spawn(|| {
            serving.ask(move |node| {
                busy.send(()).unwrap();
                // the second question is on its way before this one is over
                is_asked.recv().unwrap();
                std::thread::sleep(Duration::from_millis(200));
                node.notes.push(Note::Unwatched { folder: "f".into(), why: "gone".into() });
            })
        });
        is_busy.recv().unwrap();
        asking.send(()).unwrap();
        let told = told.clone();
        let seen = serving.ask(move |_| told.lock().unwrap().clone());
        assert_eq!(seen, ["watched folder f: gone"]);
    });
}
