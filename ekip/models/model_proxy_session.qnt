// The life of one model-proxy session and its calls (ekip/src/model.rs, meter.rs).
// Session: Open -> Closing (finish sets `closing`) -> Closed (finish has charged what was held).
// A call: Reading (accepted, request being read) -> Held (reserved at the ledger, in flight)
//   -> Settled (answered) | Charged (the session's end charged what was held) ; or Refused.
// `GUARD` says whether `reserve` looks at `closing`. The code today has no such look: only
// the listener does, when it accepts.
module model_proxy_session {
  type Call = str
  type Phase = Idle | Reading | Held | Settled | Charged | Refused
  type Session = Open | Closing | Closed

  const GUARD: bool
  pure val CALLS = Set("a", "b")

  var session: Session
  var calls: Call -> Phase

  action init = all {
    session' = Open,
    calls' = CALLS.mapBy(_ => Idle),
  }

  // the listener takes a call in only while the session is open
  action accept(c) = all {
    calls.get(c) == Idle, session == Open,
    calls' = calls.set(c, Reading), session' = session,
  }
  action turnedAway(c) = all {
    calls.get(c) == Idle, session != Open,
    calls' = calls.set(c, Refused), session' = session,
  }
  // reserve: held under the ledger lock, before anything is sent
  action reserve(c) = all {
    calls.get(c) == Reading,
    if (GUARD) session == Open else true,
    calls' = calls.set(c, Held), session' = session,
  }
  action refuse(c) = all {
    calls.get(c) == Reading,
    if (GUARD) session != Open else false,
    calls' = calls.set(c, Refused), session' = session,
  }
  action answered(c) = all {
    calls.get(c) == Held, calls' = calls.set(c, Settled), session' = session,
  }
  // finish: closing is set, then what is still held is charged, then the ledger closes
  action finishBegins = all { session == Open, session' = Closing, calls' = calls }
  action finishEnds = all {
    session == Closing,
    session' = Closed,
    calls' = calls.keys().mapBy(c => if (calls.get(c) == Held) Charged else calls.get(c)),
  }

  action step = {
    nondet c = CALLS.oneOf()
    any {
      accept(c), turnedAway(c), reserve(c), refuse(c), answered(c),
      finishBegins, finishEnds,
    }
  }

  // must never happen: a call is held at the ledger after the session has closed
  val noHoldAfterClose = session == Closed implies CALLS.forall(c => calls.get(c) != Held)
}

module model_proxy_session_unguarded { import model_proxy_session(GUARD = false).* }
module model_proxy_session_guarded { import model_proxy_session(GUARD = true).* }
