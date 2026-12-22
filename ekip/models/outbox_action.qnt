// State model of the ekip outbox action lifecycle
// (ekip/src/holds.rs, ekip/src/outbox.rs, ekip/src/adapter.rs).
module outbox_action {
  type ActionId = str
  type Tier = str      // "Free" | "Delay" | "Approval"
  type Say = str       // "None" | "Yes" | "No"
  type DoneRes = str   // "None" | "Ok" | "Err"
  type State = str     // "None" | "Unheld" | "UnheldUndone" | "Waiting" | "Cancelled" | "Expired"
                       // | "Going" | "Done" | "Failed" | "Reverting" | "Reverted" | "RevertFailed"

  type Action = {
    emitted: bool,
    person: bool,
    hasRef: bool,
    kindTier: Tier,
    inverse: bool,
    tainted: bool,
    held: bool,
    tier: Tier,
    until: int,
    answer: Say,
    answerMs: int,
    actUndone: bool,
    forwardGo: bool,
    forwardDone: DoneRes,
    backGo: bool,
    backDone: DoneRes,
    applyCount: int,
    revertCount: int,
    appliedAfterActUndo: bool,
    appliedAfterRefUndo: bool,
    releasedIllegally: bool,
    terminalState: State,
    terminalBroken: bool,
  }

  pure val ACTIONS: Set[ActionId] = Set("a1", "a2")

  var now: int
  var refUndone: bool
  var acts: ActionId -> Action

  pure def emptyAction: Action = {
    emitted: false, person: false, hasRef: false, kindTier: "Approval",
    inverse: true, tainted: false, held: false, tier: "Approval", until: 0,
    answer: "None", answerMs: -1, actUndone: false, forwardGo: false,
    forwardDone: "None", backGo: false, backDone: "None",
    applyCount: 0, revertCount: 0,
    appliedAfterActUndo: false, appliedAfterRefUndo: false,
    releasedIllegally: false, terminalState: "None", terminalBroken: false,
  }

  pure def tierUp(t: Tier): Tier =
    if (t == "Free") "Delay" else "Approval"

  // holds::decide (ekip/src/holds.rs:170-177)
  pure def decide(kindTier: Tier, inverse: bool, tainted: bool): Tier = {
    val base = if (inverse) kindTier else "Approval"
    if (tainted) tierUp(base) else base
  }

  // Kernel::cards_inner state fold (ekip/src/outbox.rs:436-471)
  pure def cardState(a: Action, curNow: int, isRefUndone: bool): State = {
    if (not(a.emitted)) "None"
    else if (not(a.held)) {
      if (a.actUndone) "UnheldUndone" else "Unheld"
    } else if (a.forwardGo and a.backGo) {
      if (a.backDone == "Ok") "Reverted"
      else if (a.backDone == "Err") "RevertFailed"
      else "Reverting"
    } else if (a.forwardGo) {
      if (a.forwardDone == "Ok") "Done"
      else if (a.forwardDone == "Err") "Failed"
      else "Going"
    } else {
      val undone = a.actUndone or (a.hasRef and isRefUndone)
      if (undone or a.answer == "No") "Cancelled"
      else if (
        a.tier == "Approval"
        and not(a.person)
        and curNow >= a.until
        and not(a.answer == "Yes" and a.answerMs <= a.until)
      ) "Expired"
      else "Waiting"
    }
  }

  pure def isTerminal(s: State): bool =
    s.in(Set("UnheldUndone", "Cancelled", "Expired", "Failed", "Reverted", "RevertFailed"))

  pure def trackTerminal(a: Action, curNow: int, isRefUndone: bool): Action = {
    val s = cardState(a, curNow, isRefUndone)
    if (a.terminalState == "None") {
      if (isTerminal(s)) { ...a, terminalState: s } else a
    } else {
      if (s != a.terminalState) { ...a, terminalBroken: true } else a
    }
  }

  pure def updateAllTerminals(m: ActionId -> Action, curNow: int, isRefUndone: bool): ActionId -> Action =
    ACTIONS.mapBy(id => trackTerminal(m.get(id), curNow, isRefUndone))

  action init = all {
    now' = 0,
    refUndone' = false,
    acts' = ACTIONS.mapBy(_ => emptyAction),
  }

  // Writer emits an action into the outbox space
  action emitAction(id: ActionId, person: bool, hasRef: bool, kindTier: Tier, inverse: bool, tainted: bool): bool = {
    val a = acts.get(id)
    all {
      not(a.emitted),
      val updated = {
        ...a,
        emitted: true, person: person, hasRef: hasRef,
        kindTier: kindTier, inverse: inverse, tainted: tainted,
      }
      acts' = updateAllTerminals(acts.set(id, updated), now, refUndone),
      now' = now,
      refUndone' = refUndone,
    }
  }

  // Node: step_holds first loop (ekip/src/outbox.rs:176-214)
  action nodeHold(id: ActionId): bool = {
    val a = acts.get(id)
    all {
      a.emitted,
      not(a.held),
      not(a.actUndone),
      val t = decide(a.kindTier, a.inverse, a.tainted)
      val u = if (t == "Free") now else if (t == "Delay") now + 1 else now + 2
      val updated = { ...a, held: true, tier: t, until: u }
      acts' = updateAllTerminals(acts.set(id, updated), now, refUndone),
      now' = now,
      refUndone' = refUndone,
    }
  }

  // Person: Session::answer (ekip/src/outbox.rs:602-621)
  action personAnswer(id: ActionId, say: Say): bool = {
    val a = acts.get(id)
    all {
      a.held,
      a.answer == "None",
      cardState(a, now, refUndone) == "Waiting",
      val updated = { ...a, answer: say, answerMs: now }
      acts' = updateAllTerminals(acts.set(id, updated), now, refUndone),
      now' = now,
      refUndone' = refUndone,
    }
  }

  // Person: Session::undo(act) (ekip/src/kernel.rs:1469-1494)
  action personUndoAct(id: ActionId): bool = {
    val a = acts.get(id)
    all {
      a.emitted,
      not(a.actUndone),
      val updated = { ...a, actUndone: true }
      acts' = updateAllTerminals(acts.set(id, updated), now, refUndone),
      now' = now,
      refUndone' = refUndone,
    }
  }

  // Person: Session::undo(ref)
  action personUndoRef: bool = all {
    not(refUndone),
    refUndone' = true,
    acts' = updateAllTerminals(acts, now, true),
    now' = now,
  }

  // Clock advances
  action tickClock: bool = all {
    now < 4,
    now' = now + 1,
    acts' = updateAllTerminals(acts, now + 1, refUndone),
    refUndone' = refUndone,
  }

  // Node: step_holds release forward Go (ekip/src/outbox.rs:219-234)
  action nodeGoForward(id: ActionId): bool = {
    val a = acts.get(id)
    val s = cardState(a, now, refUndone)
    val mayGo = s == "Waiting" and (
      a.answer == "Yes"
      or (a.answer == "None" and (
        a.person
        or a.tier == "Free"
        or (a.tier == "Delay" and now >= a.until)
      ))
    )
    all {
      a.held,
      not(a.forwardGo),
      mayGo,
      val illegal = a.actUndone or (a.hasRef and refUndone) or a.answer == "No"
        or (a.tier == "Approval" and not(a.person) and not(a.answer == "Yes" and a.answerMs <= a.until))
        or (a.tier == "Delay" and not(a.person) and a.answer != "Yes" and now < a.until)
      val updated = { ...a, forwardGo: true, releasedIllegally: a.releasedIllegally or illegal }
      acts' = updateAllTerminals(acts.set(id, updated), now, refUndone),
      now' = now,
      refUndone' = refUndone,
    }
  }

  // Node: step_holds release inverse Go (ekip/src/outbox.rs:236-243)
  action nodeGoRevert(id: ActionId): bool = {
    val a = acts.get(id)
    all {
      a.held,
      not(a.backGo),
      a.actUndone,
      a.inverse,
      cardState(a, now, refUndone) == "Done",
      val updated = { ...a, backGo: true }
      acts' = updateAllTerminals(acts.set(id, updated), now, refUndone),
      now' = now,
      refUndone' = refUndone,
    }
  }

  // Adapter: Follower::step forward Go (ekip/src/adapter.rs:153-167, 177-205)
  // Models real code: sent_of checks refUndone, body_of does NOT check actUndone.
  action adapterForward(id: ActionId, applyOk: bool): bool = {
    val a = acts.get(id)
    all {
      a.forwardGo,
      a.forwardDone == "None",
      if (a.hasRef and refUndone) {
        val updated = { ...a, forwardDone: "Err" }
        acts' = updateAllTerminals(acts.set(id, updated), now, refUndone)
      } else {
        val updated = {
          ...a,
          forwardDone: if (applyOk) "Ok" else "Err",
          applyCount: a.applyCount + 1,
          appliedAfterActUndo: a.appliedAfterActUndo or a.actUndone,
          appliedAfterRefUndo: a.appliedAfterRefUndo or (a.hasRef and refUndone),
        }
        acts' = updateAllTerminals(acts.set(id, updated), now, refUndone)
      },
      now' = now,
      refUndone' = refUndone,
    }
  }

  // Adapter: Follower::step inverse Go (ekip/src/adapter.rs:150-167)
  action adapterRevert(id: ActionId, revertOk: bool): bool = {
    val a = acts.get(id)
    all {
      a.backGo,
      a.backDone == "None",
      val updated = {
        ...a,
        backDone: if (revertOk) "Ok" else "Err",
        revertCount: a.revertCount + 1,
      }
      acts' = updateAllTerminals(acts.set(id, updated), now, refUndone),
      now' = now,
      refUndone' = refUndone,
    }
  }

  action step = any {
    nondet id = ACTIONS.oneOf()
    nondet person = Set(true, false).oneOf()
    nondet hasRef = Set(true, false).oneOf()
    nondet kindTier = Set("Free", "Delay", "Approval").oneOf()
    nondet inverse = Set(true, false).oneOf()
    nondet tainted = Set(true, false).oneOf()
    emitAction(id, person, hasRef, kindTier, inverse, tainted),

    nondet id = ACTIONS.oneOf()
    nodeHold(id),

    nondet id = ACTIONS.oneOf()
    nondet say = Set("Yes", "No").oneOf()
    personAnswer(id, say),

    nondet id = ACTIONS.oneOf()
    personUndoAct(id),

    personUndoRef,
    tickClock,

    nondet id = ACTIONS.oneOf()
    nodeGoForward(id),

    nondet id = ACTIONS.oneOf()
    nodeGoRevert(id),

    nondet id = ACTIONS.oneOf()
    nondet ok = Set(true, false).oneOf()
    adapterForward(id, ok),

    nondet id = ACTIONS.oneOf()
    nondet ok = Set(true, false).oneOf()
    adapterRevert(id, ok),
  }

  // --- Invariants (rules from history note & build-log) ---

  // Rule 1: A held action is never released before its hold condition is satisfied.
  val invHoldCondition = ACTIONS.forall(id => not(acts.get(id).releasedIllegally))

  // Rule 2: An outbox action is applied at most once and reverted at most once.
  val invAtMostOnce = ACTIONS.forall(id => {
    val a = acts.get(id)
    a.applyCount <= 1 and a.revertCount <= 1 and (a.applyCount > 0 implies a.forwardGo)
  })

  // Rule 3: An adapter failure remains visible as Failed / RevertFailed, never Done / Reverted.
  val invFailureVisible = ACTIONS.forall(id => {
    val a = acts.get(id)
    val s = cardState(a, now, refUndone)
    (a.forwardDone == "Err" implies (s == "Failed" and not(a.backGo)))
      and (a.backDone == "Err" implies s == "RevertFailed")
  })

  // Rule 4a: An action whose referred item was undone is never applied outside afterwards.
  val invUndoneRefNotApplied = ACTIONS.forall(id => not(acts.get(id).appliedAfterRefUndo))

  // Rule 4b: An action that a person already undid is never applied outside afterwards.
  val invUndoneActNotApplied = ACTIONS.forall(id => not(acts.get(id).appliedAfterActUndo))

  // Rule 5: Terminal states (Cancelled, Expired, Failed, Reverted, RevertFailed) never change.
  val invTerminalStable = ACTIONS.forall(id => not(acts.get(id).terminalBroken))

  // Rule 6: An inverse Go is only emitted after forward Done(Ok) on an inverse kind.
  val invRevertRequiresDone = ACTIONS.forall(id => {
    val a = acts.get(id)
    a.backGo implies (a.forwardDone == "Ok" and a.inverse and a.actUndone)
  })
}
