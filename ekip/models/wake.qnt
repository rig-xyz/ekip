// The wake lifecycle of one agent on the node (ekip/src/node.rs open/close, agent.rs
// open_wake/NOT_UNTAKEN_FAILED). Only what moves a state.
module wake {
  type Phase = Idle | Live
  type Sub = NoSub | Armed | Spent
  type Last = Never | Good | Untaken | Taken   // how the last session closed

  var phase: Phase
  var sub: Sub
  var taken: bool     // the open session has done something (turn, tool call or write)
  var held: bool      // the node backs the agent off
  var last: Last
  var opens: int      // sessions opened while held (must stay 0)

  action init = all {
    phase' = Idle, sub' = NoSub, taken' = false, held' = false, last' = Never, opens' = 0,
  }

  // a person or an event arms a subscription
  action arm = all {
    sub == NoSub or sub == Spent,
    sub' = Armed,
    phase' = phase, taken' = taken, held' = held, last' = last, opens' = opens,
  }

  // the node opens a session: needs a live sub, idle, and not held. Opening spends the sub.
  action open = all {
    phase == Idle, sub == Armed, not(held),
    phase' = Live, sub' = Spent, taken' = false, held' = held, last' = last, opens' = opens,
  }

  // the session does something; it may subscribe again before it ends
  action act = all {
    phase == Live,
    taken' = true,
    phase' = phase, sub' = sub, held' = held, last' = last, opens' = opens,
  }
  action resubscribe = all {
    phase == Live, taken,
    sub' = Armed,
    phase' = phase, taken' = taken, held' = held, last' = last, opens' = opens,
  }

  // it ends well, or failed after doing something, or capped: the sub stays spent
  action closeTaken = all {
    phase == Live, taken,
    phase' = Idle, last' = Taken, held' = false,
    sub' = sub, taken' = false, opens' = opens,
  }

  // it failed having done nothing: the sub is not spent, and the node holds it back
  action closeUntaken = all {
    phase == Live, not(taken),
    phase' = Idle, last' = Untaken, held' = true,
    sub' = Armed, taken' = false, opens' = opens,
  }

  // the backoff runs out
  action release = all {
    held, phase == Idle,
    held' = false,
    phase' = phase, sub' = sub, taken' = taken, last' = last, opens' = opens,
  }

  action step = any { arm, open, act, resubscribe, closeTaken, closeUntaken, release }

  // never: a session opened while held
  val notOpenWhileHeld = not(phase == Live and held)
  // an untaken failure never loses the wake: idle after it, the agent is still armed
  val noLostWake = (phase == Idle and last == Untaken) implies sub == Armed
  // held only while armed (otherwise a person's retry would be blocked for nothing)
  val heldMeansArmed = held implies (sub == Armed)
  // a live session is never taken without a spent or re-armed sub
  val liveHasSub = phase == Live implies sub != NoSub
}
