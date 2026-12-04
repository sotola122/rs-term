/-!
# Session link and reconnect state machine

A model of how `Session` (`crates/rs-term-core/src/session.rs`) moves its
`Link` (`crates/rs-term-core/src/session/link.rs`) and its `Recovery`:

* `Link`: `Link::{Disconnected, Opening, Open, Waiting { reason }, Lost}`; the
  serial parameters and the port error are left out (no transition looks at
  them);
* `St.reconnect`: `Recovery::policy.enabled`;
* `St.wait`: `Recovery::wait`, reduced to `Wait::released` (`none` when there
  is no wait). The wait's timers (`next_try`, `free_since`, `settle`, ...) only
  decide *when* `Session::due_reopen` fires; the model makes that the event
  `reopenDue`. `Wait::attempt` is `None` in every reachable `Waiting` state and
  is left out.

`step` is the transition function, one event per `Session` method. Theorems:

* `disconnect_holds`: after a user disconnect the link stays `Disconnected`
  (in particular nothing opens the port) until a user connect;
* `loss_without_reconnect_stays_lost`: with auto-reconnect off, a port loss
  ends in `Lost` and no automatic event (loss, open results, due reopen)
  leaves it: only a user command can open the port again;
* `released_wait_opens_only_by_reopenDue_or_connect`: a wait that began with
  `release` reaches `Opening` (or `Open`) only through `reopenDue` (the settle
  time has passed and the device is free) or a user connect;
* `reachable_wait`: in every reachable state `Waiting` has a wait and
  `Disconnected`, `Open` and `Lost` have none.
-/

namespace Formal.Link

/-- `WaitReason` (`session/link.rs`): `Lost(_)` or `Released`. -/
inductive Reason where
  | lost
  | released
  deriving Repr, DecidableEq

/-- `Link` (`session/link.rs`) without its parameters and errors. `opened` is
`Link::Open`. -/
inductive Link where
  | disconnected
  | opening
  | opened
  | waiting (reason : Reason)
  | lost
  deriving Repr, DecidableEq

/-- The parts of `Session` the link transitions read and write. -/
structure St where
  link : Link
  /-- `Recovery::policy.enabled`. -/
  reconnect : Bool
  /-- `Recovery::wait`: `some released` while there is a wait. -/
  wait : Option Bool
  deriving Repr, DecidableEq

/-- A new session (`Session::new`): disconnected, auto-reconnect off
(`ReconnectPolicy::default`), no wait. -/
def St.init : St := { link := .disconnected, reconnect := false, wait := none }

/-- The `Session` methods that move the link. -/
inductive Event where
  /-- `Session::begin_connect` (user). -/
  | connect
  /-- `Session::disconnect` (user). -/
  | disconnect
  /-- `Session::note_port_lost`, from `IoEvent::PortLost` or a port thread
  that ended (`poll_events`). -/
  | portLost
  /-- `Session::finish_connect` of the current open with a port. -/
  | openOk
  /-- `Session::finish_connect` of the current open with an error (or a port
  thread that cannot start): `open_failed`. -/
  | openFailed
  /-- `Session::release` (user). -/
  | release
  /-- `Session::due_reopen` returns an open: the retry interval has passed and
  the device has been present and free for the settle time. -/
  | reopenDue
  /-- `Session::set_reconnect` (user). -/
  | setReconnect (on : Bool)
  deriving Repr, DecidableEq

/-- Commands a user (key, menu, control client) gives. -/
def Event.isUser : Event → Bool
  | .connect | .disconnect | .release | .setReconnect _ => true
  | .portLost | .openOk | .openFailed | .reopenDue => false

/-- `Session::start_waiting`. -/
def startWaiting (s : St) (r : Reason) : St :=
  { s with link := .waiting r, wait := some (r == .released) }

/-- One transition, method by method (`session.rs`):

* `begin_connect_with`: refused (`AlreadyOpen`) while `Opening` / `Open`;
  else the wait is dropped and the link is `Opening` (`start_open`);
* `disconnect`: the wait is dropped, `Disconnected`;
* `note_port_lost`: only from `Open`; `Waiting(Lost)` with auto-reconnect on,
  else `Lost`;
* `finish_connect`: only while `Opening` (an overtaken open is `Cancelled`);
  with a port: wait dropped, `Open`; with an error: `open_failed`, which ends
  a retry after a loss in `Lost` when auto-reconnect is off now, sends any
  other retry back to `Waiting(Lost)` (keeping `released`), makes a first open
  wait when auto-reconnect is on, and else ends `Disconnected`;
* `release`: refused (`NotOpen`) while `Disconnected`; else
  `Waiting(Released)`;
* `due_reopen_with`: only from `Waiting` with a wait: `Opening` (the wait
  stays, with its attempt);
* `set_reconnect`: turning it off ends a wait after a loss (not after
  `release`) in `Lost`; turning it on makes `Lost` wait. -/
def step (s : St) : Event → St
  | .connect =>
    match s.link with
    | .opening | .opened => s
    | _ => { s with link := .opening, wait := none }
  | .disconnect => { s with link := .disconnected, wait := none }
  | .portLost =>
    match s.link with
    | .opened => if s.reconnect then startWaiting s .lost else { s with link := .lost }
    | _ => s
  | .openOk =>
    match s.link with
    | .opening => { s with link := .opened, wait := none }
    | _ => s
  | .openFailed =>
    match s.link with
    | .opening =>
      match s.wait with
      | some released =>
        if !released && !s.reconnect then { s with wait := none, link := .lost }
        else { s with link := .waiting .lost }
      | none => if s.reconnect then startWaiting s .lost else { s with link := .disconnected }
    | _ => s
  | .release =>
    match s.link with
    | .disconnected => s
    | _ => startWaiting s .released
  | .reopenDue =>
    match s.link, s.wait with
    | .waiting _, some _ => { s with link := .opening }
    | _, _ => s
  | .setReconnect on =>
    let s' := { s with reconnect := on }
    match s.link with
    | .waiting .lost => if !on && s.wait == some false then { s' with wait := none, link := .lost } else s'
    | .lost => if on then startWaiting s' .lost else s'
    | _ => s'

/-- The state after a sequence of events. -/
def run (s : St) (evs : List Event) : St := evs.foldl step s

@[simp] theorem run_nil (s : St) : run s [] = s := rfl
@[simp] theorem run_cons (s : St) (e : Event) (evs : List Event) :
    run s (e :: evs) = run (step s e) evs := rfl

/-- A property kept by every event of a class holds along any sequence of
such events. -/
theorem run_inv (P : St → Prop) (ok : Event → Prop)
    (h : ∀ s e, P s → ok e → P (step s e)) :
    ∀ (s : St) (evs : List Event), P s → (∀ e ∈ evs, ok e) → P (run s evs)
  | _, [], hs, _ => hs
  | s, e :: evs, hs, he =>
    run_inv P ok h (step s e) evs (h s e hs (he e (by simp)))
      (fun e' h' => he e' (by simp [h']))

/-! ## A user disconnect holds until a user connect -/

theorem disconnected_step (s : St) (e : Event) (hs : s.link = .disconnected ∧ s.wait = none)
    (he : e ≠ .connect) : (step s e).link = .disconnected ∧ (step s e).wait = none := by
  obtain ⟨hl, hw⟩ := hs
  cases e with
  | connect => exact absurd rfl he
  | setReconnect on => simp [step, hl, hw]
  | _ => simp [step, hl, hw]

/-- After `disconnect`, any events but a user connect leave the link
`Disconnected`: no loss, open result, due reopen, release or reconnect
setting opens the port. Every state on the way is such a run (of a prefix). -/
theorem disconnect_holds (s : St) (evs : List Event) (h : ∀ e ∈ evs, e ≠ .connect) :
    (run (step s .disconnect) evs).link = .disconnected :=
  (run_inv (fun s => s.link = .disconnected ∧ s.wait = none) (· ≠ .connect)
    (fun s e hs he => disconnected_step s e hs he) _ evs ⟨rfl, rfl⟩ h).1

/-! ## Without auto-reconnect a loss holds until a user command -/

theorem lost_step (s : St) (e : Event) (hs : s.link = .lost) (he : e.isUser = false) :
    (step s e).link = .lost := by
  cases e <;> simp_all [Event.isUser, step]

/-- With auto-reconnect off, a port loss ends in `Lost`, and no automatic
event (another loss, an open result, a due reopen) leaves it: the port is
opened again only after a user command. -/
theorem loss_without_reconnect_stays_lost (s : St) (hopen : s.link = .opened)
    (hoff : s.reconnect = false) (evs : List Event) (h : ∀ e ∈ evs, e.isUser = false) :
    (run (step s .portLost) evs).link = .lost :=
  run_inv (fun s => s.link = .lost) (fun e => e.isUser = false)
    (fun s e hs he => lost_step s e hs he) _ evs (by simp [step, hopen, hoff]) h

/-- A retry after a loss whose open fails while auto-reconnect is off ends in
`Lost` (`open_failed`), so the session does not keep retrying. -/
theorem failed_retry_without_reconnect_is_lost (s : St) (hopen : s.link = .opening)
    (hwait : s.wait = some false) (hoff : s.reconnect = false) :
    (step s .openFailed).link = .lost := by
  simp [step, hopen, hwait, hoff]

/-! ## A released wait opens only by `reopenDue` or a user connect -/

/-- A wait that began with `release` (or its failed retries), or a
disconnected session. -/
def releasedOrIdle (s : St) : Prop :=
  (∃ r, s.link = .waiting r) ∧ s.wait = some true ∨ s.link = .disconnected ∧ s.wait = none

theorem releasedOrIdle_step (s : St) (e : Event) (hs : releasedOrIdle s)
    (he : e ≠ .reopenDue ∧ e ≠ .connect) : releasedOrIdle (step s e) := by
  obtain ⟨hdue, hcon⟩ := he
  rcases hs with ⟨⟨r, hl⟩, hw⟩ | ⟨hl, hw⟩
  · cases e with
    | connect => exact absurd rfl hcon
    | reopenDue => exact absurd rfl hdue
    | disconnect => exact Or.inr ⟨rfl, rfl⟩
    | release => exact Or.inl ⟨⟨.released, by simp [step, hl, startWaiting]⟩, by simp [step, hl, startWaiting]⟩
    | setReconnect on =>
      left
      cases r <;> simp [step, hl, hw]
    | _ => left; simp [step, hl, hw]
  · right
    exact disconnected_step s e ⟨hl, hw⟩ hcon

/-- From a wait that began with `release`, the link reaches `Opening` or
`Open` only through `reopenDue` (settle time over, device free) or a user
connect: no other event, user or automatic, opens the port. -/
theorem released_wait_opens_only_by_reopenDue_or_connect (s : St) (r : Reason)
    (hl : s.link = .waiting r) (hw : s.wait = some true) (evs : List Event)
    (h : ∀ e ∈ evs, e ≠ .reopenDue ∧ e ≠ .connect) :
    (run s evs).link ≠ .opening ∧ (run s evs).link ≠ .opened := by
  have := run_inv releasedOrIdle (fun e => e ≠ .reopenDue ∧ e ≠ .connect)
    releasedOrIdle_step s evs (Or.inl ⟨⟨r, hl⟩, hw⟩) h
  rcases this with ⟨⟨r', hl'⟩, _⟩ | ⟨hl', _⟩ <;> simp [hl']

/-- A failed retry of a released wait goes back to waiting, whatever the
auto-reconnect setting (`open_failed` keeps `released`). -/
theorem released_retry_failure_waits (s : St) (hopen : s.link = .opening)
    (hwait : s.wait = some true) :
    (step s .openFailed).link = .waiting .lost ∧ (step s .openFailed).wait = some true := by
  simp [step, hopen, hwait]

/-! ## Reachable states -/

/-- The wait exists exactly where the Rust relies on it. -/
def waitShape (s : St) : Prop :=
  (s.link = .disconnected → s.wait = none) ∧ (s.link = .opened → s.wait = none) ∧
    (s.link = .lost → s.wait = none) ∧ (∀ r, s.link = .waiting r → s.wait ≠ none)

theorem waitShape_step (s : St) (e : Event) (hs : waitShape s) : waitShape (step s e) := by
  obtain ⟨hd, ho, hl, hw⟩ := hs
  unfold waitShape
  cases e with
  | connect => cases h : s.link <;> simp_all [step]
  | disconnect => simp [step]
  | portLost => cases h : s.link <;> cases hr : s.reconnect <;> simp_all [step, startWaiting]
  | openOk => cases h : s.link <;> simp_all [step]
  | openFailed =>
    cases h : s.link <;> simp_all [step]
    cases hw' : s.wait with
    | none => cases s.reconnect <;> simp [startWaiting]
    | some b => cases b <;> cases s.reconnect <;> simp
  | release => cases h : s.link <;> simp_all [step, startWaiting]
  | reopenDue =>
    cases h : s.link <;> simp_all [step]
    cases s.wait <;> simp_all
  | setReconnect on =>
    cases h : s.link with
    | waiting r =>
      cases r <;> simp_all [step]
      split <;> simp_all
    | lost => cases on <;> simp_all [step, startWaiting]
    | _ => simp_all [step]

/-- In every state reachable from a new session, `Waiting` has a wait and
`Disconnected`, `Open` and `Lost` have none. -/
theorem reachable_wait (evs : List Event) : waitShape (run St.init evs) :=
  run_inv waitShape (fun _ => True) (fun s e hs _ => waitShape_step s e hs) St.init evs
    (by simp [waitShape, St.init]) (fun _ _ => trivial)

/-! ## Encoding for the conformance vectors -/

def Reason.name : Reason → String
  | .lost => "Lost"
  | .released => "Released"

def Link.name : Link → String
  | .disconnected => "Disconnected"
  | .opening => "Opening"
  | .opened => "Open"
  | .waiting _ => "Waiting"
  | .lost => "Lost"

def Link.reason? : Link → Option Reason
  | .waiting r => some r
  | _ => none

def Event.name : Event → String
  | .connect => "connect"
  | .disconnect => "disconnect"
  | .portLost => "port_lost"
  | .openOk => "open_ok"
  | .openFailed => "open_failed"
  | .release => "release"
  | .reopenDue => "reopen_due"
  | .setReconnect false => "reconnect_off"
  | .setReconnect true => "reconnect_on"

/-- Every abstract state: 6 link values × 3 waits × 2 settings. -/
def allStates : List St := Id.run do
  let links : List Link :=
    [.disconnected, .opening, .opened, .waiting .lost, .waiting .released, .lost]
  let mut out := []
  for l in links do
    for w in [none, some false, some true] do
      for r in [false, true] do
        out := out ++ [{ link := l, reconnect := r, wait := w : St }]
  return out

def allEvents : List Event :=
  [.connect, .disconnect, .portLost, .openOk, .openFailed, .release, .reopenDue,
    .setReconnect false, .setReconnect true]

end Formal.Link
