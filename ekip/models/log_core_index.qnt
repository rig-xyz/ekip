// State model for log-core: writers' files, node `heads` memory, and SQLite index
// (ekip/src/index.rs, ekip/src/store.rs, ekip/src/kernel.rs).
//
// Models two writers ("w1", "w2") with Pass-1-kept chains on disk, node persistent
// `heads`, and the SQLite index (`files`, `lost`, `unknown`, `events` order) across
// external disk changes, `tx()` (`query`/`emit`), `inspect()`, `rebuild()`, and `accept(w)`.

module log_core_index {
  type Ev = { id: int, by: str, clock: int, dep: int, kind: str }
  type Head = { seen: bool, count: int, head: int }

  pure val WRITERS: Set[str] = Set("w1", "w2", "w3")
  pure val NO_HEAD: Head = { seen: false, count: 0, head: 0 }
  pure val MAX_EVENTS: int = 5

  var nextId: int
  var disk: str -> List[Ev]
  var diskGen: str -> int
  var heads: str -> Head
  var idxBuilt: bool
  var idxGen: str -> int
  var idxLost: Set[str]
  var idxUnknown: Set[str]
  var idxEvents: List[Ev]
  var lastCallOk: bool
  var lastAction: str
  var otherHeadPreserved: bool

  pure def wentBackwards(h: Head, chain: List[Ev]): bool =
    h.seen and (chain.length() < h.count or chain[h.count - 1].id != h.head)

  pure def hasUnknown(chain: List[Ev]): bool =
    chain.select(e => e.kind == "unk").length() > 0

  pure def diskDamaged(d: str -> List[Ev], h: str -> Head): bool =
    WRITERS.exists(w => wentBackwards(h.get(w), d.get(w)) or hasUnknown(d.get(w)))

  pure def tailClock(chain: List[Ev]): int =
    if (chain.length() == 0) 0 else chain[chain.length() - 1].clock

  pure def maxEventClock(evs: List[Ev]): int =
    evs.foldl(0, (m, e) => if (e.clock > m) e.clock else m)

  pure def allDiskEvents(d: str -> List[Ev]): List[Ev] =
    d.get("w1").concat(d.get("w2")).concat(d.get("w3"))

  pure def prevOf(ev: Ev, d: str -> List[Ev]): int = {
    val chain = d.get(ev.by)
    val idxs = chain.indices().filter(i => chain[i].id == ev.id)
    idxs.fold(0, (acc, i) => if (i > 0) chain[i - 1].id else acc)
  }

  pure def depsOf(ev: Ev, d: str -> List[Ev], allIds: Set[int]): Set[int] = {
    val p = prevOf(ev, d)
    val s1 = if (p != 0 and allIds.contains(p)) Set(p) else Set()
    if (ev.dep != 0 and ev.dep != ev.id and allIds.contains(ev.dep)) s1.union(Set(ev.dep)) else s1
  }

  pure def evLess(a: Ev, b: Ev): bool =
    a.clock < b.clock or (a.clock == b.clock and a.id < b.id)

  // Deterministic Kahn topological sort matching ekip/src/merge.rs:order over Pass-1 lines.
  pure def mergeOrder(d: str -> List[Ev]): List[Ev] = {
    val allEvs = allDiskEvents(d)
    val allIds = allEvs.foldl(Set(), (s, e) => s.union(Set(e.id)))
    val initAcc = { done: List(), doneIds: Set() }
    val res = range(0, allEvs.length()).foldl(initAcc, (acc, _step) => {
      val rem = allEvs.select(e => not(acc.doneIds.contains(e.id)))
      val ready = rem.select(e => depsOf(e, d, allIds).subseteq(acc.doneIds))
      val pool = if (ready.length() > 0) ready else rem
      val pick = pool.foldl(pool[0], (best, e) => if (evLess(e, best)) e else best)
      { done: acc.done.append(pick), doneIds: acc.doneIds.union(Set(pick.id)) }
    })
    res.done
  }

  pure def rebuiltEvents(d: str -> List[Ev]): List[Ev] =
    mergeOrder(d).select(e => e.kind == "ok")

  pure def rebuildState(d: str -> List[Ev], h: str -> Head):
      { lost: Set[str], unk: Set[str], newHeads: str -> Head, evs: List[Ev] } = {
    val lost = WRITERS.filter(w => wentBackwards(h.get(w), d.get(w)))
    val unk = WRITERS.filter(w => hasUnknown(d.get(w)))
    val newHeads = WRITERS.mapBy(w =>
      if (lost.contains(w) or d.get(w).length() == 0) h.get(w)
      else { seen: true, count: d.get(w).length(), head: d.get(w)[d.get(w).length() - 1].id }
    )
    { lost: lost, unk: unk, newHeads: newHeads, evs: rebuiltEvents(d) }
  }

  pure def isStale(built: bool, ig: str -> int, dg: str -> int): bool =
    not(built) or WRITERS.exists(w => ig.get(w) != dg.get(w))

  action init = all {
    nextId' = 1,
    disk' = WRITERS.mapBy(_ => List()),
    diskGen' = WRITERS.mapBy(_ => 0),
    heads' = WRITERS.mapBy(_ => NO_HEAD),
    idxBuilt' = true,
    idxGen' = WRITERS.mapBy(_ => 0),
    idxLost' = Set(),
    idxUnknown' = Set(),
    idxEvents' = List(),
    lastCallOk' = false,
    lastAction' = "init",
    otherHeadPreserved' = true,
  }

  // External sync appends a Pass-1-kept line to writer w's file on disk.
  action diskAppend = {
    nondet w = oneOf(WRITERS)
    nondet kind = oneOf(Set("ok", "rej", "unk"))
    val chain = disk.get(w)
    val t = tailClock(chain)
    nondet clock = oneOf(Set(t + 1, t + 2, t + 10))
    val existingIds = allDiskEvents(disk).foldl(Set(0), (s, e) => s.union(Set(e.id)))
    nondet dep = oneOf(existingIds)
    all {
      nextId <= MAX_EVENTS,
      val ev = { id: nextId, by: w, clock: clock, dep: dep, kind: kind }
      all {
        nextId' = nextId + 1,
        disk' = disk.set(w, chain.append(ev)),
        diskGen' = diskGen.set(w, diskGen.get(w) + 1),
        heads' = heads,
        idxBuilt' = idxBuilt,
        idxGen' = idxGen,
        idxLost' = idxLost,
        idxUnknown' = idxUnknown,
        idxEvents' = idxEvents,
        lastCallOk' = false,
        lastAction' = "diskAppend",
        otherHeadPreserved' = true,
      }
    }
  }

  // Writer file loses its tail (truncation, older copy, mid-chain tamper, or deletion).
  action diskTruncate = {
    nondet w = oneOf(WRITERS)
    val chain = disk.get(w)
    all {
      chain.length() > 0,
      nondet k = oneOf(range(0, chain.length()).foldl(Set(), (s, i) => s.union(Set(i))))
      all {
        nextId' = nextId,
        disk' = disk.set(w, chain.slice(0, k)),
        diskGen' = diskGen.set(w, diskGen.get(w) + 1),
        heads' = heads,
        idxBuilt' = idxBuilt,
        idxGen' = idxGen,
        idxLost' = idxLost,
        idxUnknown' = idxUnknown,
        idxEvents' = idxEvents,
        lastCallOk' = false,
        lastAction' = "diskTruncate",
        otherHeadPreserved' = true,
      }
    }
  }

  // Writer file is replaced by a forked history of the same length.
  action diskFork = {
    nondet w = oneOf(WRITERS)
    val chain = disk.get(w)
    all {
      chain.length() > 0,
      nextId <= MAX_EVENTS,
      val prefix = chain.slice(0, chain.length() - 1)
      val t = tailClock(prefix)
      val forked = { id: nextId, by: w, clock: t + 1, dep: 0, kind: "ok" }
      all {
        nextId' = nextId + 1,
        disk' = disk.set(w, prefix.append(forked)),
        diskGen' = diskGen.set(w, diskGen.get(w) + 1),
        heads' = heads,
        idxBuilt' = idxBuilt,
        idxGen' = idxGen,
        idxLost' = idxLost,
        idxUnknown' = idxUnknown,
        idxEvents' = idxEvents,
        lastCallOk' = false,
        lastAction' = "diskFork",
        otherHeadPreserved' = true,
      }
    }
  }

  // Delete index.sqlite; persistent `heads` outside the swarm folder is untouched.
  action deleteIndex = all {
    nextId' = nextId,
    disk' = disk,
    diskGen' = diskGen,
    heads' = heads,
    idxBuilt' = false,
    idxGen' = WRITERS.mapBy(_ => -1),
    idxLost' = Set(),
    idxUnknown' = Set(),
    idxEvents' = List(),
    lastCallOk' = false,
    lastAction' = "deleteIndex",
    otherHeadPreserved' = true,
  }

  // inspect(): refresh if stale and commit index + heads even when damaged.
  action kernelInspect = {
    val stale = isStale(idxBuilt, idxGen, diskGen)
    val r = rebuildState(disk, heads)
    all {
      nextId' = nextId,
      disk' = disk,
      diskGen' = diskGen,
      heads' = if (stale) r.newHeads else heads,
      idxBuilt' = true,
      idxGen' = if (stale) diskGen else idxGen,
      idxLost' = if (stale) r.lost else idxLost,
      idxUnknown' = if (stale) r.unk else idxUnknown,
      idxEvents' = if (stale) r.evs else idxEvents,
      lastCallOk' = false,
      lastAction' = "inspect",
      otherHeadPreserved' = true,
    }
  }

  // Normal tx() read call (query): refresh, check damaged(), rollback on error.
  action kernelQuery = {
    val stale = isStale(idxBuilt, idxGen, diskGen)
    val r = rebuildState(disk, heads)
    val effLost = if (stale) r.lost else idxLost
    val effUnk = if (stale) r.unk else idxUnknown
    val ok = effLost == Set() and effUnk == Set()
    all {
      nextId' = nextId,
      disk' = disk,
      diskGen' = diskGen,
      heads' = if (ok and stale) r.newHeads else heads,
      idxBuilt' = if (ok) true else idxBuilt,
      idxGen' = if (ok and stale) diskGen else idxGen,
      idxLost' = if (ok and stale) r.lost else idxLost,
      idxUnknown' = if (ok and stale) r.unk else idxUnknown,
      idxEvents' = if (ok and stale) r.evs else idxEvents,
      lastCallOk' = ok,
      lastAction' = "query",
      otherHeadPreserved' = true,
    }
  }

  // Normal tx() write call (emit -> admit -> release):
  // Mirrors ekip/src/index.rs:1267-1270: sets out_of_order iff `events` has (ms,c) >= e.at.
  action kernelEmit = {
    nondet w = oneOf(WRITERS)
    val stale = isStale(idxBuilt, idxGen, diskGen)
    val r = rebuildState(disk, heads)
    val effLost = if (stale) r.lost else idxLost
    val effUnk = if (stale) r.unk else idxUnknown
    val effEvs = if (stale) r.evs else idxEvents
    val effHeads = if (stale) r.newHeads else heads
    val ok = effLost == Set() and effUnk == Set()
    val chain = disk.get(w)
    val floor = if (maxEventClock(effEvs) > tailClock(chain)) maxEventClock(effEvs) else tailClock(chain)
    val newClock = floor + 1
    all {
      nextId <= MAX_EVENTS,
      if (not(ok)) all {
        nextId' = nextId,
        disk' = disk,
        diskGen' = diskGen,
        heads' = heads,
        idxBuilt' = idxBuilt,
        idxGen' = idxGen,
        idxLost' = idxLost,
        idxUnknown' = idxUnknown,
        idxEvents' = idxEvents,
        lastCallOk' = false,
        lastAction' = "emitRefused",
        otherHeadPreserved' = true,
      } else {
        val ev = { id: nextId, by: w, clock: newClock, dep: 0, kind: "ok" }
        val newChain = chain.append(ev)
        val newDisk = disk.set(w, newChain)
        val newGen = diskGen.set(w, diskGen.get(w) + 1)
        val newHeads = effHeads.set(w, { seen: true, count: newChain.length(), head: ev.id })
        // Actual code guard (ekip/src/index.rs:1267-1270): checks `events` only!
        val later = effEvs.select(e => e.clock >= newClock).length() > 0
        all {
          nextId' = nextId + 1,
          disk' = newDisk,
          diskGen' = newGen,
          heads' = newHeads,
          idxBuilt' = true,
          idxGen' = newGen,
          idxLost' = Set(),
          idxUnknown' = Set(),
          idxEvents' = if (later) rebuiltEvents(newDisk) else effEvs.append(ev),
          lastCallOk' = true,
          lastAction' = "emit",
          otherHeadPreserved' = true,
        }
      }
    }
  }

  // rebuild(): unconditional rebuild_inner() + commit, then damaged().
  action kernelRebuild = {
    val r = rebuildState(disk, heads)
    all {
      nextId' = nextId,
      disk' = disk,
      diskGen' = diskGen,
      heads' = r.newHeads,
      idxBuilt' = true,
      idxGen' = diskGen,
      idxLost' = r.lost,
      idxUnknown' = r.unk,
      idxEvents' = r.evs,
      lastCallOk' = false,
      lastAction' = "rebuild",
      otherHeadPreserved' = true,
    }
  }

  // accept(w): forget heads[w] only, rebuild_inner() + commit, then damaged().
  action kernelAccept = {
    nondet w = oneOf(WRITERS)
    val cleared = heads.set(w, NO_HEAD)
    val r = rebuildState(disk, cleared)
    val otherPreserved = WRITERS.filter(u => u != w).forall(u =>
      not(heads.get(u).seen) or (r.newHeads.get(u).seen and r.newHeads.get(u).count >= heads.get(u).count)
    )
    all {
      nextId' = nextId,
      disk' = disk,
      diskGen' = diskGen,
      heads' = r.newHeads,
      idxBuilt' = true,
      idxGen' = diskGen,
      idxLost' = r.lost,
      idxUnknown' = r.unk,
      idxEvents' = r.evs,
      lastCallOk' = false,
      lastAction' = "accept",
      otherHeadPreserved' = otherPreserved,
    }
  }

  action step = any {
    diskAppend,
    diskTruncate,
    diskFork,
    deleteIndex,
    kernelInspect,
    kernelQuery,
    kernelEmit,
    kernelRebuild,
    kernelAccept,
  }

  // --- Rules / Invariants ---

  // Rule 1: A normal call (query / emit) never succeeds while any writer went backwards
  // from `heads` or holds an unknown kernel record.
  val invNeverAnswerWhenDamaged =
    lastCallOk implies not(diskDamaged(disk, heads))

  // Rule 2: `heads` never stores a zero count, and `accept(w)` never forgets another writer.
  val invHeadsIntegrity =
    otherHeadPreserved and WRITERS.forall(w => heads.get(w).seen implies heads.get(w).count >= 1)

  // Rule 3: While an unknown kernel record sits on disk, `accept(w)` never leaves the node healthy.
  val invUnknownSurvivesAccept =
    not(lastAction == "accept" and WRITERS.exists(w => hasUnknown(disk.get(w))) and idxLost == Set() and idxUnknown == Set())

  // Rule 4 (History Rule 6): Whenever the index is current and healthy, the live `events` order
  // equals the order produced by rebuilding from the writers' files.
  val invLiveEqualsRebuild =
    (idxBuilt and idxGen == diskGen and idxLost == Set() and idxUnknown == Set())
      implies (idxEvents == rebuiltEvents(disk))

  val invCore = invNeverAnswerWhenDamaged and invHeadsIntegrity and invUnknownSurvivesAccept
}
