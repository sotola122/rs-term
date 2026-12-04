/-!
# XMODEM stop-and-wait

A model of one XMODEM file transfer between the sender in
`crates/rs-term-core/src/transfer/sender.rs` and the receiver in
`crates/rs-term-core/src/transfer/receiver.rs`, from the first data block
(after the start character) to the end of the file.

## What is modelled

* Sender (`Sender`): the current block (`Current` / `number`), the retransmit
  copy (`packet`), `ack_open` and `block_queued`, and the output that
  `take_output` hands out (`out`). An ACK advances only while `ack_open`
  (`on_byte`); it is opened by `take_output` after a new block went out. NAK
  and the timer (`on_timer`) send `packet` again (`resend`). An ACK that
  passes `ack_open` drops what `out` still holds, retransmissions of the block
  it answers (`Config.dropStale`: the fix to `sender.rs` this model found).
* Receiver (`Receiver`): `expected` (the block number, mod 256), `eot_seen`
  and the delivered blocks. A block numbered `expected` is stored and ACKed,
  one numbered `expected - 1` is ACKed again without storing, any other
  number cancels (`on_block`); the first EOT is NAKed and the second ends the
  file (`on_eot`). The code is stricter in three ways the model leaves out,
  none of which can end a transfer that the model lets finish with the whole
  file, only delay or cancel it: the block numbered `expected - 1` has other
  data than the one stored (a repeated stretch of the line that read as a
  block; the line here repeats whole messages, so a repeat always carries the
  stored data) cancels; the second EOT ends the file only after the NAK for
  the first has been taken from the output (`eot_nak_out`: a sender repeats
  its EOT only after it has that NAK, so an earlier one is data, and a
  repeated EOT in the same tick of the model's line costs the code one more
  round trip); and it cancels at the second EOT while a damaged block has not
  come again (`lost`; the model has no damaged blocks, and `safety` below
  already shows that a receiver that finishes holds the whole file).
* Untimed: a timer may fire at any tick (`Sender.timer`, `Receiver.timer`).
  Block contents, CRC / checksum and its fallback, partial blocks, resync,
  CAN counting and the retry limits are left out: a damaged block is a lost
  one (the receiver NAKs it, which the free-running receiver timer already
  covers), and the retry limits only end a transfer early (the model may only
  do more than the code).

## Channel model

A serial line is a FIFO byte pipe: it can lose or damage bytes (noise, an
overrun) but does not reorder them. Each direction is a FIFO list in which
any message may be lost (`Step.dropFwd`, `Step.dropBwd`) or repeated in place
(`Step.dupFwd`, `Step.dupBwd`); order is kept. A real line does not repeat,
but nothing in the proof needs that; duplicates also come from the endpoints
(retransmissions, repeated ACKs for duplicate blocks).

Each side runs in ticks as `App::transfer_tick`
(`crates/rs-term/src/app/transfer.rs`) does: `feed` everything received since
the last tick, then `poll` (the timer), then `take_output`, which a tick may
skip when the port's transmit window is full (`tx_has_room`;
`Config.deferral`). Line latency is taken as zero against the tick: what one
side wrote before the other side's tick is read by that tick, in one piece.
Without this (a burst of two ACKs read in two ticks with a `take_output`
between them), no ACK rule can tell a late duplicate ACK from a fresh one,
because an XMODEM ACK carries no block number.

## Results

* `safety` / `safety_rust`: with one ACK per handed-out block (`ack_open`)
  and stale retransmissions dropped by the ACK (`Config.rust`), every
  reachable state delivers blocks `0 … k-1` of the file in order (so without
  duplicates, `delivered_nodup`), and a receiver that has finished holds the
  whole file. Without the drop, the same holds when every tick takes its
  output (`safety_ackOpenOnly_without_deferral`).
* `original_rule_unsafe`: the original rule (any ACK in the data state
  advances) has a run in which the receiver finishes with block 0 of 2 and
  reports success, even when every tick takes its output: a retransmitted
  block is ACKed twice and both ACKs advance the sender.
* `current_rule_unsafe_with_deferral`: `ack_open` alone (`Config.ackOpenOnly`)
  with a skipped `take_output` has such a run too: the retransmission that
  waited in `out` goes out in front of the next block, the receiver ACKs it
  as a duplicate and that ACK passes `ack_open` for the next block, which the
  line lost.
-/

namespace Formal.StopAndWait

/-- What the receiver sends: ACK, NAK, or the cancel sequence (CAN × 8). -/
inductive Resp where
  | ack
  | nak
  | can
  deriving Repr, DecidableEq

/-- What the sender sends: block `i` of the file (0-based; on the wire it has
the number `wireNum i` and the data of block `i`), or EOT. -/
inductive Msg where
  | blk (i : Nat)
  | eot
  deriving Repr, DecidableEq

/-- The number byte of block `i`: XMODEM numbers from 1 and wraps at 256
(`Sender::number`, `wrapping_add`). -/
def wireNum (i : Nat) : Nat := (i + 1) % 256

/-- Which ACKs the sender takes in the data and EOT states. -/
inductive AckRule where
  /-- The original `sender.rs` (commit 2f61b12): any ACK advances. -/
  | anyAck
  /-- `sender.rs` now: one ACK per block that `take_output` handed out
  (`ack_open`). -/
  | perBlock
  deriving Repr, DecidableEq

structure Config where
  rule : AckRule
  /-- An ACK that passes the gate also discards the retransmissions of the
  block it answers that still wait in `out`. -/
  dropStale : Bool
  /-- A tick may skip `take_output` (`transfer_tick` with a full transmit
  window). -/
  deferral : Bool
  deriving Repr, DecidableEq

/-- `sender.rs` (one ACK per block that went out; an ACK that moves the
sender on drops the untaken retransmissions of the old block) driven by
`transfer_tick`. -/
def Config.rust : Config := { rule := .perBlock, dropStale := true, deferral := true }
/-- `sender.rs` with `ack_open` but before stale retransmissions were dropped. -/
def Config.ackOpenOnly : Config := { rule := .perBlock, dropStale := false, deferral := true }
/-- The original sender. -/
def Config.original : Config := { rule := .anyAck, dropStale := false, deferral := true }

inductive SPhase where
  /-- `State::Data`. -/
  | data
  /-- `State::Eot`. -/
  | eot
  /-- `TransferStatus::Done`. -/
  | done
  /-- `TransferStatus::Failed`. -/
  | failed
  deriving Repr, DecidableEq

/-- `Sender` (`sender.rs`) in an XMODEM data phase. -/
structure Sender where
  phase : SPhase
  /-- The block being sent (0-based); the number of blocks in `eot`. -/
  cur : Nat
  /-- `ack_open`. -/
  ackOpen : Bool
  /-- `block_queued`. -/
  queued : Bool
  /-- `out`: written by the sender, not yet taken. -/
  out : List Msg
  deriving Repr, DecidableEq

/-- After the start character: `begin_file` queued block 0, or EOT for an
empty file (`send_data`). -/
def Sender.init (n : Nat) : Sender :=
  if 0 < n then { phase := .data, cur := 0, ackOpen := false, queued := true, out := [.blk 0] }
  else { phase := .eot, cur := 0, ackOpen := false, queued := true, out := [.eot] }

/-- `packet`: what a retransmission sends. -/
def Sender.packet (s : Sender) : Msg :=
  match s.phase with
  | .data => .blk s.cur
  | _ => .eot

def Sender.finished (s : Sender) : Bool :=
  match s.phase with
  | .done | .failed => true
  | _ => false

/-- `data_acked` → `send_data` (`send_block` or `send_eot`): the next block,
or EOT after the last one. -/
def Sender.advance (n : Nat) (s : Sender) : Sender :=
  if s.cur + 1 < n then
    { s with phase := .data, cur := s.cur + 1, out := s.out ++ [.blk (s.cur + 1)], queued := true }
  else { s with phase := .eot, cur := s.cur + 1, out := s.out ++ [.eot], queued := true }

/-- An ACK that passes the gate closes `ack_open` and, with
`Config.dropStale`, drops what is still in `out`: only retransmissions of the
block it answers (`on_byte`). -/
def Sender.accept (cfg : Config) (s : Sender) : Sender :=
  { s with ackOpen := false, out := if cfg.dropStale then [] else s.out }

/-- `Sender::on_byte` in the data and EOT states. -/
def Sender.onResp (cfg : Config) (n : Nat) (s : Sender) : Resp → Sender
  | .ack =>
    match cfg.rule, s.ackOpen with
    | .perBlock, false => s
    | _, _ =>
      match s.phase with
      | .data => Sender.advance n (s.accept cfg)
      | .eot => { s.accept cfg with phase := .done }
      | _ => s.accept cfg
  | .nak =>
    match s.phase with
    | .data | .eot => { s with out := s.out ++ [s.packet] }
    | _ => s
  | .can => { s with phase := .failed }

/-- `Transfer::feed`: byte by byte until the transfer is over. -/
def Sender.feed (cfg : Config) (n : Nat) : Sender → List Resp → Sender
  | s, [] => s
  | s, r :: rs => if s.finished then s else Sender.feed cfg n (s.onResp cfg n r) rs

/-- `poll` → `on_timer` when the deadline has passed: `resend`. -/
def Sender.timer (s : Sender) : Sender :=
  match s.phase with
  | .data | .eot => { s with out := s.out ++ [s.packet] }
  | _ => s

inductive RPhase where
  | running
  | done
  | failed
  deriving Repr, DecidableEq

/-- `Receiver` (`receiver.rs`) in an XMODEM data phase; `delivered` is what
`store` kept (written or `pending`), in order. -/
structure Receiver (α : Type) where
  phase : RPhase
  /-- `expected`: the next block number, mod 256. -/
  expected : Nat
  /-- `eot_seen`. -/
  eotSeen : Bool
  delivered : List α
  deriving Repr, DecidableEq

/-- `Receiver::xmodem`: `expected = 1`. -/
def Receiver.init {α : Type} : Receiver α :=
  { phase := .running, expected := 1, eotSeen := false, delivered := [] }

/-- An in-sequence block: `store`, `expected.wrapping_add(1)`, `eot_seen`
cleared. -/
def Receiver.accept {α : Type} (r : Receiver α) (payload : α) : Receiver α :=
  { r with
    delivered := r.delivered ++ [payload]
    expected := (r.expected + 1) % 256
    eotSeen := false }

/-- A block (`Receiver::on_byte` at SOH / STX clears `eot_seen`, then
`on_block` outside the YMODEM header phase). -/
def Receiver.onBlock {α : Type} (r : Receiver α) (num : Nat) (payload : α) : Receiver α × List Resp :=
  let r := { r with eotSeen := false }
  if num = r.expected then (r.accept payload, [.ack])
  else if num = (r.expected + 255) % 256 then (r, [.ack])
  else ({ r with phase := .failed }, [.can])

/-- `Receiver::on_eot` outside the YMODEM header phase. -/
def Receiver.onEot {α : Type} (r : Receiver α) : Receiver α × List Resp :=
  if r.eotSeen then ({ r with phase := .done }, [.ack]) else ({ r with eotSeen := true }, [.nak])

/-- One message. The receiver sees only the number and the data of a block. -/
def Receiver.onMsg {α : Type} (data : Nat → α) (r : Receiver α) : Msg → Receiver α × List Resp
  | .blk i => r.onBlock (wireNum i) (data i)
  | .eot => r.onEot

/-- `Transfer::feed`: message by message until the transfer is over. -/
def Receiver.feed {α : Type} (data : Nat → α) : Receiver α → List Msg → Receiver α × List Resp
  | r, [] => (r, [])
  | r, m :: ms =>
    match r.phase with
    | .running =>
      let p := r.onMsg data m
      let q := Receiver.feed data p.1 ms
      (q.1, p.2 ++ q.2)
    | _ => (r, [])

/-- `poll` → `on_timer` asking for the block again (`nak`). -/
def Receiver.timer {α : Type} (r : Receiver α) : List Resp :=
  match r.phase with
  | .running => [.nak]
  | _ => []

/-- Both ends and the two directions of the line. -/
structure Sys (α : Type) where
  snd : Sender
  rcv : Receiver α
  /-- Sender → receiver, oldest first. -/
  fwd : List Msg
  /-- Receiver → sender, oldest first. -/
  bwd : List Resp
  deriving Repr, DecidableEq

def Sys.init {α : Type} (n : Nat) : Sys α :=
  { snd := Sender.init n, rcv := Receiver.init, fwd := [], bwd := [] }

/-- `take_output`: hand `out` to the line; a new block opens `ack_open`. -/
def Sender.handOut (s : Sender) : Sender :=
  { s with out := [], queued := false, ackOpen := s.ackOpen || s.queued }

/-- One sender tick: feed all that arrived, maybe the timer, maybe take the
output. -/
def Sys.senderTick {α : Type} (cfg : Config) (n : Nat) (timer handOut : Bool) (st : Sys α) : Sys α :=
  let s1 := st.snd.feed cfg n st.bwd
  let s2 := if timer then s1.timer else s1
  if handOut then { st with snd := s2.handOut, fwd := st.fwd ++ s2.out, bwd := [] }
  else { st with snd := s2, bwd := [] }

/-- One receiver tick: feed all that arrived, maybe the timer, send. -/
def Sys.receiverTick {α : Type} (data : Nat → α) (timer : Bool) (st : Sys α) : Sys α :=
  let p := st.rcv.feed data st.fwd
  { st with rcv := p.1, fwd := [], bwd := st.bwd ++ p.2 ++ (if timer then p.1.timer else []) }

/-- The list with its `i`-th element repeated right after it (unchanged when
there is none). -/
def dupAt {β : Type} (l : List β) (i : Nat) : List β := l.take (i + 1) ++ l.drop i

theorem mem_dupAt {β : Type} (l : List β) (i : Nat) (x : β) (h : x ∈ dupAt l i) : x ∈ l := by
  rcases List.mem_append.mp h with h | h
  · exact List.mem_of_mem_take h
  · exact List.mem_of_mem_drop h

@[simp] theorem dupAt_nil {β : Type} (i : Nat) : dupAt ([] : List β) i = [] := by simp [dupAt]

/-- The moves of the system. -/
inductive Step {α : Type} (cfg : Config) (n : Nat) (data : Nat → α) : Sys α → Sys α → Prop where
  | sender (st : Sys α) (timer handOut : Bool) (h : handOut = true ∨ cfg.deferral = true) :
      Step cfg n data st (st.senderTick cfg n timer handOut)
  | receiver (st : Sys α) (timer : Bool) : Step cfg n data st (st.receiverTick data timer)
  /-- The line loses a message to the receiver. -/
  | dropFwd (st : Sys α) (i : Nat) : Step cfg n data st { st with fwd := st.fwd.eraseIdx i }
  /-- The line loses a message to the sender. -/
  | dropBwd (st : Sys α) (i : Nat) : Step cfg n data st { st with bwd := st.bwd.eraseIdx i }
  /-- The line repeats a message to the receiver (in place). -/
  | dupFwd (st : Sys α) (i : Nat) : Step cfg n data st { st with fwd := dupAt st.fwd i }
  /-- The line repeats a message to the sender (in place). -/
  | dupBwd (st : Sys α) (i : Nat) : Step cfg n data st { st with bwd := dupAt st.bwd i }

/-- The states a transfer of an `n`-block file can reach. -/
inductive Reach {α : Type} (cfg : Config) (n : Nat) (data : Nat → α) : Sys α → Prop where
  | init : Reach cfg n data (Sys.init n)
  | step {st st' : Sys α} : Reach cfg n data st → Step cfg n data st st' → Reach cfg n data st'

/-- The receiver holds blocks `0, 1, …, k-1` of the file in this order (so no
block twice and none skipped), at most the whole file, and all of it once it
has finished. -/
def Safe {α : Type} (n : Nat) (data : Nat → α) (st : Sys α) : Prop :=
  st.rcv.delivered = (List.range st.rcv.delivered.length).map data ∧
    st.rcv.delivered.length ≤ n ∧ (st.rcv.phase = .done → st.rcv.delivered.length = n)

instance {α : Type} [DecidableEq α] (n : Nat) (data : Nat → α) (st : Sys α) :
    Decidable (Safe n data st) := by
  unfold Safe; infer_instance

/-! ## The invariant -/

/-- Responses of one round: ACKs first, then NAKs. -/
def AcksThenNaks : List Resp → Prop
  | [] => True
  | .ack :: r => AcksThenNaks r
  | .nak :: r => ∀ x ∈ r, x = .nak
  | .can :: _ => False

theorem acksThenNaks_of_naks : ∀ (l : List Resp), (∀ x ∈ l, x = .nak) → AcksThenNaks l
  | [], _ => trivial
  | x :: r, h => by
    have hx := h x (by simp)
    subst hx
    exact fun y hy => h y (by simp [hy])

theorem acksThenNaks_append : ∀ (l l' : List Resp), AcksThenNaks l → (∀ x ∈ l', x = .nak) →
    AcksThenNaks (l ++ l')
  | [], l', _, h' => acksThenNaks_of_naks l' h'
  | .ack :: r, l', h, h' => acksThenNaks_append r l' h h'
  | .nak :: r, l', h, h' => by
    intro x hx
    rcases List.mem_append.mp hx with hx | hx
    · exact h x hx
    · exact h' x hx
  | .can :: _, _, h, _ => h.elim

theorem acksThenNaks_noCan : ∀ (l : List Resp), AcksThenNaks l → ∀ x ∈ l, x ≠ .can
  | [], _, _, hx => by simp at hx
  | .ack :: r, h, x, hx => by
    rcases List.mem_cons.mp hx with hx | hx
    · subst hx; decide
    · exact acksThenNaks_noCan r h x hx
  | .nak :: r, h, x, hx => by
    rcases List.mem_cons.mp hx with hx | hx
    · subst hx; decide
    · rw [h x hx]; decide
  | .can :: _, h, _, _ => h.elim

theorem acksThenNaks_eraseIdx : ∀ (l : List Resp) (i : Nat), AcksThenNaks l → AcksThenNaks (l.eraseIdx i)
  | [], _, _ => by simp [AcksThenNaks]
  | .ack :: r, 0, h => by simp only [List.eraseIdx_cons_zero]; exact h
  | .ack :: r, i + 1, h => by
    simp only [List.eraseIdx_cons_succ]; exact acksThenNaks_eraseIdx r i h
  | .nak :: r, 0, h => by simp only [List.eraseIdx_cons_zero]; exact acksThenNaks_of_naks r h
  | .nak :: r, i + 1, h => by
    simp only [List.eraseIdx_cons_succ, AcksThenNaks]
    exact fun x hx => h x ((List.eraseIdx_sublist r i).subset hx)
  | .can :: _, _, h => h.elim

theorem acksThenNaks_dupAt : ∀ (l : List Resp) (i : Nat), AcksThenNaks l → AcksThenNaks (dupAt l i)
  | [], i, _ => by simp only [dupAt_nil]; trivial
  | .ack :: r, 0, h => h
  | .nak :: r, 0, h => fun x hx => by
    rcases List.mem_cons.mp hx with hx | hx
    · exact hx
    · exact h x hx
  | .ack :: r, i + 1, h => acksThenNaks_dupAt r i h
  | .nak :: r, i + 1, h => fun x hx => h x (mem_dupAt r i x hx)
  | .can :: _, _, h => h.elim

/-- What holds in each sender state. -/
def PhaseInv {α : Type} (n : Nat) (st : Sys α) : Prop :=
  match st.snd.phase with
  | .data =>
    st.snd.cur < n ∧ st.rcv.phase = .running ∧ (∀ m ∈ st.fwd ++ st.snd.out, m = .blk st.snd.cur) ∧
      st.snd.ackOpen = !st.snd.queued ∧
      ((st.rcv.delivered.length = st.snd.cur ∧ ∀ r ∈ st.bwd, r = .nak) ∨
        (st.rcv.delivered.length = st.snd.cur + 1 ∧ st.snd.queued = false ∧ AcksThenNaks st.bwd))
  | .eot | .done =>
    st.rcv.delivered.length = n ∧ (∀ m ∈ st.fwd ++ st.snd.out, m = .eot) ∧ ∀ r ∈ st.bwd, r ≠ .can
  | .failed => False

structure Inv {α : Type} (cfg : Config) (n : Nat) (data : Nat → α) (st : Sys α) : Prop where
  /-- A tick reads everything: the two directions are never both busy. -/
  excl : st.fwd = [] ∨ st.bwd = []
  deliv : st.rcv.delivered = (List.range st.rcv.delivered.length).map data
  expect : st.rcv.expected = (st.rcv.delivered.length + 1) % 256
  rcvOk : st.rcv.phase ≠ .failed
  doneAll : st.rcv.phase = .done → st.rcv.delivered.length = n
  /-- A block that has not gone out is not on the line. -/
  queuedFwd : st.snd.queued = true → st.fwd = []
  /-- Without deferral, nothing waits in `out` once the block went out. -/
  noStale : cfg.deferral = false → st.snd.queued = false → st.snd.out = []
  phase : PhaseInv n st

/-! ## Sender feeds -/

section Sender

variable (cfg : Config) (n : Nat)

theorem feed_naks : ∀ (rs : List Resp) (s : Sender), (s.phase = .data ∨ s.phase = .eot) →
    (∀ r ∈ rs, r = .nak) →
    s.feed cfg n rs = { s with out := s.out ++ List.replicate rs.length s.packet }
  | [], s, _, _ => by simp [Sender.feed]
  | r :: rs, s, hp, hr => by
    have h0 : r = .nak := hr r (by simp)
    subst h0
    have hf : s.finished = false := by rcases hp with hp | hp <;> simp [Sender.finished, hp]
    have hstep : s.onResp cfg n .nak = { s with out := s.out ++ [s.packet] } := by
      rcases hp with hp | hp <;> simp [Sender.onResp, hp]
    simp only [Sender.feed, hf, Bool.false_eq_true, ite_false, hstep]
    rw [feed_naks rs { s with out := s.out ++ [s.packet] } (by simpa using hp)
      (fun x hx => hr x (by simp [hx]))]
    simp [Sender.packet, List.replicate_succ]

theorem feed_closed (hrule : cfg.rule = .perBlock) : ∀ (rs : List Resp) (s : Sender),
    s.ackOpen = false → (s.phase = .data ∨ s.phase = .eot) → (∀ r ∈ rs, r ≠ .can) →
    s.feed cfg n rs = { s with out := s.out ++ List.replicate (rs.count .nak) s.packet }
  | [], s, _, _, _ => by simp [Sender.feed]
  | r :: rs, s, ho, hp, hr => by
    have hf : s.finished = false := by rcases hp with hp | hp <;> simp [Sender.finished, hp]
    simp only [Sender.feed, hf, Bool.false_eq_true, ite_false]
    cases r with
    | can => exact absurd rfl (hr .can (by simp))
    | ack =>
      have hstep : s.onResp cfg n .ack = s := by simp [Sender.onResp, hrule, ho]
      rw [hstep, feed_closed hrule rs s ho hp (fun x hx => hr x (by simp [hx]))]
      simp
    | nak =>
      have hstep : s.onResp cfg n .nak = { s with out := s.out ++ [s.packet] } := by
        rcases hp with hp | hp <;> simp [Sender.onResp, hp]
      rw [hstep, feed_closed hrule rs { s with out := s.out ++ [s.packet] } ho (by simpa using hp)
        (fun x hx => hr x (by simp [hx]))]
      simp [Sender.packet, List.replicate_succ]

theorem feed_finished : ∀ (rs : List Resp) (s : Sender), s.finished = true → s.feed cfg n rs = s
  | [], _, _ => rfl
  | _ :: _, s, h => by simp [Sender.feed, h]

/-- In the EOT state the sender stays there or finishes, and sends only EOT. -/
theorem feed_eot : ∀ (rs : List Resp) (s : Sender), s.phase = .eot → (∀ r ∈ rs, r ≠ .can) →
    ((s.feed cfg n rs).phase = .eot ∨ (s.feed cfg n rs).phase = .done) ∧
      (s.feed cfg n rs).queued = s.queued ∧ ∀ m ∈ (s.feed cfg n rs).out, m ∈ s.out ∨ m = .eot
  | [], s, hp, _ => ⟨Or.inl hp, rfl, fun _ hm => Or.inl hm⟩
  | r :: rs, s, hp, hr => by
    have hf : s.finished = false := by simp [Sender.finished, hp]
    have hrest := fun s' (hp' : s'.phase = .eot) => feed_eot rs s' hp' (fun x hx => hr x (by simp [hx]))
    simp only [Sender.feed, hf, Bool.false_eq_true, ite_false]
    cases r with
    | can => exact absurd rfl (hr .can (by simp))
    | nak =>
      have hstep : s.onResp cfg n .nak = { s with out := s.out ++ [.eot] } := by
        simp [Sender.onResp, hp, Sender.packet]
      rw [hstep]
      obtain ⟨h1, h2, h3⟩ := hrest { s with out := s.out ++ [.eot] } hp
      refine ⟨h1, h2, fun m hm => ?_⟩
      rcases h3 m hm with hm | hm
      · rcases List.mem_append.mp hm with hm | hm
        · exact Or.inl hm
        · exact Or.inr (by simpa using hm)
      · exact Or.inr hm
    | ack =>
      by_cases hign : cfg.rule = .perBlock ∧ s.ackOpen = false
      · have hstep : s.onResp cfg n .ack = s := by simp [Sender.onResp, hign.1, hign.2]
        rw [hstep]
        exact hrest s hp
      · have hstep : s.onResp cfg n .ack = { s.accept cfg with phase := .done } := by
          cases hrule : cfg.rule <;> cases ho : s.ackOpen <;> simp_all [Sender.onResp]
        rw [hstep, feed_finished cfg n rs _ (by simp [Sender.finished])]
        refine ⟨Or.inr rfl, rfl, fun m hm => Or.inl ?_⟩
        simp only [Sender.accept] at hm
        split at hm
        · simp at hm
        · exact hm

end Sender

/-! ## Receiver feeds -/

section Receiver

variable {α : Type} (data : Nat → α)

/-- Copies of the block before `expected`: each is ACKed, nothing stored. -/
theorem rfeed_dups (c : Nat) : ∀ (ms : List Msg) (r : Receiver α), r.phase = .running →
    (∀ m ∈ ms, m = .blk c) → r.expected = (c + 2) % 256 →
    (r.feed data ms).2 = List.replicate ms.length .ack ∧ (r.feed data ms).1.delivered = r.delivered ∧
      (r.feed data ms).1.expected = r.expected ∧ (r.feed data ms).1.phase = r.phase
  | [], r, _, _, _ => ⟨rfl, rfl, rfl, rfl⟩
  | m :: ms, r, hr, hm, he => by
    have h0 : m = .blk c := hm m (by simp)
    subst h0
    have hne : wireNum c ≠ r.expected := by simp only [wireNum, he]; omega
    have heq : wireNum c = (r.expected + 255) % 256 := by simp only [wireNum, he]; omega
    have hstep : r.onMsg data (.blk c) = ({ r with eotSeen := false }, [.ack]) := by
      simp only [Receiver.onMsg, Receiver.onBlock, ite_eq_right hne, ite_eq_left heq]
    obtain ⟨h1, h2, h3, h4⟩ := rfeed_dups c ms { r with eotSeen := false } hr
      (fun x hx => hm x (by simp [hx])) he
    simp only [hr] at h1 h2 h3 h4
    simp only [Receiver.feed, hr, hstep]
    exact ⟨by rw [h1]; simp [List.replicate_succ], h2, h3, h4⟩

/-- EOTs: nothing is stored, nothing is cancelled. -/
theorem rfeed_eots : ∀ (ms : List Msg) (r : Receiver α), r.phase ≠ .failed → (∀ m ∈ ms, m = .eot) →
    (r.feed data ms).1.delivered = r.delivered ∧ (r.feed data ms).1.expected = r.expected ∧
      (r.feed data ms).1.phase ≠ .failed ∧ ∀ x ∈ (r.feed data ms).2, x ≠ .can
  | [], r, hr, _ => by simp [Receiver.feed, hr]
  | m :: ms, r, hr, hm => by
    have h0 : m = .eot := hm m (by simp)
    subst h0
    cases hp : r.phase with
    | failed => exact absurd hp hr
    | done => simp [Receiver.feed, hp]
    | running =>
      have hrest := fun r' (hr' : r'.phase ≠ .failed) =>
        rfeed_eots ms r' hr' (fun x hx => hm x (by simp [hx]))
      cases he : r.eotSeen
      · have hstep : r.onMsg data .eot = ({ r with eotSeen := true }, [.nak]) := by
          simp [Receiver.onMsg, Receiver.onEot, he]
        obtain ⟨h1, h2, h3, h4⟩ := hrest { r with eotSeen := true } (by simp [hp])
        simp only [hp] at h1 h2 h3 h4
        simp only [Receiver.feed, hp, hstep]
        refine ⟨h1, h2, h3, fun x hx => ?_⟩
        rcases List.mem_append.mp hx with hx | hx
        · simp at hx; subst hx; decide
        · exact h4 x hx
      · have hstep : r.onMsg data .eot = ({ r with phase := .done }, [.ack]) := by
          simp [Receiver.onMsg, Receiver.onEot, he]
        obtain ⟨h1, h2, h3, h4⟩ := hrest { r with phase := .done } (by simp)
        simp only [Receiver.feed, hp, hstep]
        refine ⟨h1, h2, h3, fun x hx => ?_⟩
        rcases List.mem_append.mp hx with hx | hx
        · simp at hx; subst hx; decide
        · exact h4 x hx

end Receiver

/-! ## The invariant holds initially and is kept by every step -/

section Proof

variable {α : Type} (cfg : Config) (n : Nat) (data : Nat → α)

theorem acksThenNaks_acks : ∀ (l : List Resp), (∀ x ∈ l, x = .ack) → AcksThenNaks l
  | [], _ => trivial
  | x :: r, h => by
    have hx := h x (by simp)
    subst hx
    exact acksThenNaks_acks r (fun y hy => h y (by simp [hy]))

theorem inv_init : Inv cfg n data (Sys.init n) := by
  refine ⟨Or.inl rfl, rfl, rfl, by simp [Sys.init, Receiver.init], by simp [Sys.init, Receiver.init],
    fun _ => rfl, fun _ h => ?_, ?_⟩
  · unfold Sys.init Sender.init at h
    split at h <;> simp at h
  · unfold PhaseInv Sys.init Sender.init
    by_cases hn : 0 < n
    · simp [hn, Receiver.init]
    · have : n = 0 := by omega
      simp [Receiver.init, this]

/-- Every element of a sublist is in the list. -/
theorem mem_eraseIdx {β : Type} {l : List β} {i : Nat} {x : β} (h : x ∈ l.eraseIdx i) : x ∈ l :=
  (List.eraseIdx_sublist l i).subset h

/-- A fault of the line to the receiver (a lost or a repeated message) keeps
the invariant: it only needs the faulty line to carry nothing new. -/
theorem inv_faultFwd (st : Sys α) (f : List Msg → List Msg) (hsub : ∀ l x, x ∈ f l → x ∈ l)
    (hnil : f [] = []) (h : Inv cfg n data st) : Inv cfg n data { st with fwd := f st.fwd } := by
  obtain ⟨hex, hd, he, hr, hdn, hq, hns, hph⟩ := h
  refine ⟨?_, hd, he, hr, hdn, fun hqt => by simp [hq hqt, hnil], hns, ?_⟩
  · rcases hex with hex | hex
    · left; simp [hex, hnil]
    · right; exact hex
  · have hm : ∀ (P : Msg → Prop), (∀ m ∈ st.fwd ++ st.snd.out, P m) →
        ∀ m ∈ f st.fwd ++ st.snd.out, P m := by
      intro P hP m hm
      rcases List.mem_append.mp hm with hm | hm
      · exact hP m (List.mem_append_left _ (hsub _ _ hm))
      · exact hP m (List.mem_append_right _ hm)
    unfold PhaseInv at hph ⊢
    cases hp : st.snd.phase <;> simp only [hp] at hph ⊢
    · exact ⟨hph.1, hph.2.1, hm _ hph.2.2.1, hph.2.2.2⟩
    · exact ⟨hph.1, hm _ hph.2.1, hph.2.2⟩
    · exact ⟨hph.1, hm _ hph.2.1, hph.2.2⟩

/-- A fault of the line to the sender keeps the invariant. -/
theorem inv_faultBwd (st : Sys α) (f : List Resp → List Resp) (hsub : ∀ l x, x ∈ f l → x ∈ l)
    (hnil : f [] = []) (hat : ∀ l, AcksThenNaks l → AcksThenNaks (f l)) (h : Inv cfg n data st) :
    Inv cfg n data { st with bwd := f st.bwd } := by
  obtain ⟨hex, hd, he, hr, hdn, hq, hns, hph⟩ := h
  refine ⟨?_, hd, he, hr, hdn, hq, hns, ?_⟩
  · rcases hex with hex | hex
    · left; exact hex
    · right; simp [hex, hnil]
  · unfold PhaseInv at hph ⊢
    cases hp : st.snd.phase <;> simp only [hp] at hph ⊢
    · obtain ⟨h1, h2, h3, h4, h5⟩ := hph
      refine ⟨h1, h2, h3, h4, ?_⟩
      rcases h5 with ⟨h5, h6⟩ | ⟨h5, h6, h7⟩
      · exact Or.inl ⟨h5, fun r hr => h6 r (hsub _ _ hr)⟩
      · exact Or.inr ⟨h5, h6, hat _ h7⟩
    · exact ⟨hph.1, hph.2.1, fun r hr => hph.2.2 r (hsub _ _ hr)⟩
    · exact ⟨hph.1, hph.2.1, fun r hr => hph.2.2 r (hsub _ _ hr)⟩

/-- The end of a sender tick (timer, maybe `take_output`) from a sender `s1`
in the data state. -/
def finishTick (st : Sys α) (s1 : Sender) (timer handOut : Bool) : Sys α :=
  let s2 := if timer then s1.timer else s1
  if handOut then { st with snd := s2.handOut, fwd := st.fwd ++ s2.out, bwd := [] }
  else { st with snd := s2, bwd := [] }

theorem senderTick_eq (st : Sys α) (timer handOut : Bool) :
    st.senderTick cfg n timer handOut = finishTick st (st.snd.feed cfg n st.bwd) timer handOut := rfl

/-- A tick that leaves the sender in the data state keeps the invariant. -/
theorem finishTick_data (st : Sys α) (s1 : Sender) (timer handOut : Bool)
    (hh : handOut = true ∨ cfg.deferral = true)
    (hd : st.rcv.delivered = (List.range st.rcv.delivered.length).map data)
    (he : st.rcv.expected = (st.rcv.delivered.length + 1) % 256)
    (hp : s1.phase = .data) (hcur : s1.cur < n) (hrun : st.rcv.phase = .running)
    (hout : ∀ m ∈ s1.out, m = .blk s1.cur) (hfwd : ∀ m ∈ st.fwd, m = .blk s1.cur)
    (hopen : s1.ackOpen = !s1.queued) (hq : s1.queued = true → st.fwd = [])
    (hcase : st.rcv.delivered.length = s1.cur ∨
      (st.rcv.delivered.length = s1.cur + 1 ∧ s1.queued = false)) :
    Inv cfg n data (finishTick st s1 timer handOut) := by
  have hrf : st.rcv.phase ≠ .failed := by simp [hrun]
  have hrd : st.rcv.phase = .done → st.rcv.delivered.length = n := by simp [hrun]
  -- After the timer: same flags, output still only the current block.
  obtain ⟨s2, hs2, hp2, hc2, ho2, hq2, hout2⟩ : ∃ s2, (if timer then s1.timer else s1) = s2 ∧
      s2.phase = .data ∧ s2.cur = s1.cur ∧ s2.ackOpen = s1.ackOpen ∧ s2.queued = s1.queued ∧
      ∀ m ∈ s2.out, m = .blk s1.cur := by
    cases timer
    · exact ⟨s1, rfl, hp, rfl, rfl, rfl, hout⟩
    · refine ⟨{ s1 with out := s1.out ++ [.blk s1.cur] }, by simp [Sender.timer, hp, Sender.packet],
        hp, rfl, rfl, rfl, fun m hm => ?_⟩
      rcases List.mem_append.mp hm with hm | hm
      · exact hout m hm
      · simpa using hm
  dsimp only [finishTick]
  rw [hs2]
  cases handOut
  · have hdef : cfg.deferral = true := by simpa using hh
    simp only [Bool.false_eq_true, ite_false]
    refine ⟨Or.inr rfl, hd, he, hrf, hrd, fun h => hq (hq2 ▸ h), fun h => by simp [hdef] at h, ?_⟩
    unfold PhaseInv
    simp only [hp2, hc2]
    refine ⟨hcur, hrun, fun m hm => ?_, by rw [ho2, hq2, hopen], ?_⟩
    · rcases List.mem_append.mp hm with hm | hm
      · exact hfwd m hm
      · exact hout2 m hm
    · rcases hcase with hk | ⟨hk, hqf⟩
      · exact Or.inl ⟨hk, by simp⟩
      · exact Or.inr ⟨hk, by rw [hq2, hqf], trivial⟩
  · simp only [ite_true]
    refine ⟨Or.inr rfl, hd, he, hrf, hrd, fun h => by simp [Sender.handOut] at h,
      fun _ _ => by simp [Sender.handOut], ?_⟩
    unfold PhaseInv
    simp only [Sender.handOut, hp2, hc2]
    refine ⟨hcur, hrun, fun m hm => ?_, ?_, ?_⟩
    · rcases List.mem_append.mp hm with hm | hm
      · rcases List.mem_append.mp hm with hm | hm
        · exact hfwd m hm
        · exact hout2 m hm
      · simp at hm
    · rw [ho2, hq2, hopen]; cases s1.queued <;> rfl
    · rcases hcase with hk | ⟨hk, _⟩
      · exact Or.inl ⟨hk, by simp⟩
      · exact Or.inr ⟨hk, by simp, trivial⟩

/-- A tick that leaves the sender at EOT or done keeps the invariant. -/
theorem finishTick_eot (st : Sys α) (s1 : Sender) (timer handOut : Bool)
    (hh : handOut = true ∨ cfg.deferral = true)
    (hd : st.rcv.delivered = (List.range st.rcv.delivered.length).map data)
    (he : st.rcv.expected = (st.rcv.delivered.length + 1) % 256)
    (hrf : st.rcv.phase ≠ .failed) (hk : st.rcv.delivered.length = n)
    (hp : s1.phase = .eot ∨ s1.phase = .done)
    (hout : ∀ m ∈ s1.out, m = .eot) (hfwd : ∀ m ∈ st.fwd, m = .eot)
    (hq : s1.queued = true → st.fwd = []) :
    Inv cfg n data (finishTick st s1 timer handOut) := by
  obtain ⟨s2, hs2, hp2, hq2, hout2⟩ : ∃ s2, (if timer then s1.timer else s1) = s2 ∧
      (s2.phase = .eot ∨ s2.phase = .done) ∧ s2.queued = s1.queued ∧ ∀ m ∈ s2.out, m = .eot := by
    cases timer
    · exact ⟨s1, rfl, hp, rfl, hout⟩
    · rcases hp with hp | hp
      · refine ⟨{ s1 with out := s1.out ++ [.eot] }, by simp [Sender.timer, hp, Sender.packet],
          Or.inl hp, rfl, fun m hm => ?_⟩
        rcases List.mem_append.mp hm with hm | hm
        · exact hout m hm
        · simpa using hm
      · exact ⟨s1, by simp [Sender.timer, hp], Or.inr hp, rfl, hout⟩
  have hph : ∀ (s : Sender) (f : List Msg), (s.phase = .eot ∨ s.phase = .done) → (∀ m ∈ f ++ s.out, m = .eot) →
      PhaseInv n { st with snd := s, fwd := f, bwd := [] } := by
    intro s f hps hf
    unfold PhaseInv
    rcases hps with hps | hps <;> simp only [hps] <;> exact ⟨hk, hf, by simp⟩
  dsimp only [finishTick]
  rw [hs2]
  cases handOut
  · have hdef : cfg.deferral = true := by simpa using hh
    simp only [Bool.false_eq_true, ite_false]
    refine ⟨Or.inr rfl, hd, he, hrf, fun _ => hk, fun h => hq (hq2 ▸ h), fun h => by simp [hdef] at h,
      hph _ _ hp2 (fun m hm => ?_)⟩
    rcases List.mem_append.mp hm with hm | hm
    · exact hfwd m hm
    · exact hout2 m hm
  · simp only [ite_true]
    refine ⟨Or.inr rfl, hd, he, hrf, fun _ => hk, fun h => by simp [Sender.handOut] at h,
      fun _ _ => by simp [Sender.handOut], hph _ _ (by simpa [Sender.handOut] using hp2) (fun m hm => ?_)⟩
    simp only [Sender.handOut, List.append_nil] at hm
    rcases List.mem_append.mp hm with hm | hm
    · exact hfwd m hm
    · exact hout2 m hm

/-- A sender tick keeps the invariant (per-block ACKs; stale retransmissions
dropped or never deferred). -/
theorem inv_sender (hrule : cfg.rule = .perBlock) (hstale : cfg.dropStale = true ∨ cfg.deferral = false)
    (st : Sys α) (timer handOut : Bool) (hh : handOut = true ∨ cfg.deferral = true)
    (h : Inv cfg n data st) : Inv cfg n data (st.senderTick cfg n timer handOut) := by
  obtain ⟨hex, hd, he, hr, hdn, hq, hns, hph⟩ := h
  rw [senderTick_eq]
  unfold PhaseInv at hph
  cases hp : st.snd.phase <;> simp only [hp] at hph
  · -- data
    obtain ⟨hcur, hrun, hmsg, hopen, hcase⟩ := hph
    have hfwd : ∀ m ∈ st.fwd, m = .blk st.snd.cur := fun m hm => hmsg m (List.mem_append_left _ hm)
    have hout : ∀ m ∈ st.snd.out, m = .blk st.snd.cur :=
      fun m hm => hmsg m (List.mem_append_right _ hm)
    by_cases hall : ∀ r ∈ st.bwd, r = .nak
    · -- Only NAKs: the block goes out again.
      rw [feed_naks cfg n st.bwd st.snd (Or.inl hp) hall]
      refine finishTick_data cfg n data st
        { st.snd with out := st.snd.out ++ List.replicate st.bwd.length st.snd.packet }
        timer handOut hh hd he hp hcur hrun ?_ hfwd hopen hq ?_
      · intro m hm
        rcases List.mem_append.mp hm with hm | hm
        · exact hout m hm
        · rw [(List.mem_replicate.mp hm).2]; simp [Sender.packet, hp]
      · rcases hcase with ⟨hk, _⟩ | ⟨hk, hqf, _⟩
        · exact Or.inl hk
        · exact Or.inr ⟨hk, hqf⟩
    · -- An ACK: the receiver has the block (case B) and it comes first.
      rcases hcase with ⟨_, hnaks⟩ | ⟨hk, hqf, hat⟩
      · exact absurd hnaks hall
      · obtain ⟨rest, hb⟩ : ∃ rest, st.bwd = .ack :: rest := by
          cases hb : st.bwd with
          | nil => rw [hb] at hall; simp at hall
          | cons r0 rest =>
            rw [hb] at hat hall
            cases r0 with
            | ack => exact ⟨rest, rfl⟩
            | can => exact hat.elim
            | nak =>
              refine absurd (fun x hx => ?_) hall
              rcases List.mem_cons.mp hx with hx | hx
              · exact hx
              · exact hat x hx
        rw [hb] at hat hex
        have hfwd0 : st.fwd = [] := by
          rcases hex with hex | hex
          · exact hex
          · simp at hex
        have hopen' : st.snd.ackOpen = true := by simp [hopen, hqf]
        have hfin : st.snd.finished = false := by simp [Sender.finished, hp]
        have hstep : st.snd.onResp cfg n .ack = Sender.advance n (st.snd.accept cfg) := by
          simp [Sender.onResp, hrule, hopen', hp]
        have hbase : (if cfg.dropStale then [] else st.snd.out) = [] := by
          rcases hstale with hs | hs
          · simp [hs]
          · simp [hns hs hqf]
        have hnc : ∀ x ∈ rest, x ≠ .can := acksThenNaks_noCan _ hat
        rw [hb]
        simp only [Sender.feed, hfin, Bool.false_eq_true, ite_false, hstep]
        by_cases hc : st.snd.cur + 1 < n
        · have hadv : Sender.advance n (st.snd.accept cfg) =
              { st.snd with
                ackOpen := false, phase := .data, cur := st.snd.cur + 1
                out := [.blk (st.snd.cur + 1)], queued := true } := by
            simp only [Sender.advance, Sender.accept, hc, ite_true]
            rw [hbase]; rfl
          rw [hadv, feed_closed cfg n hrule rest _ rfl (Or.inl rfl) hnc]
          apply finishTick_data cfg n data st _ timer handOut hh hd he rfl hc hrun _ (by simp [hfwd0])
            rfl (fun _ => hfwd0) (Or.inl hk)
          intro m hm
          rcases List.mem_append.mp hm with hm | hm
          · simpa using hm
          · rw [(List.mem_replicate.mp hm).2]; simp [Sender.packet]
        · have hadv : Sender.advance n (st.snd.accept cfg) =
              { st.snd with
                ackOpen := false, phase := .eot, cur := st.snd.cur + 1
                out := [.eot], queued := true } := by
            simp only [Sender.advance, Sender.accept, hc, ite_false]
            rw [hbase]; rfl
          rw [hadv, feed_closed cfg n hrule rest _ rfl (Or.inr rfl) hnc]
          apply finishTick_eot cfg n data st _ timer handOut hh hd he (by simp [hrun]) (by omega)
            (Or.inl rfl) _ (by simp [hfwd0]) (fun _ => hfwd0)
          intro m hm
          rcases List.mem_append.mp hm with hm | hm
          · simpa using hm
          · rw [(List.mem_replicate.mp hm).2]; simp [Sender.packet]
  · -- EOT
    obtain ⟨hk, hmsg, hnc⟩ := hph
    obtain ⟨h1, h2, h3⟩ := feed_eot cfg n st.bwd st.snd hp hnc
    apply finishTick_eot cfg n data st _ timer handOut hh hd he hr hk h1
    · intro m hm
      rcases h3 m hm with hm | hm
      · exact hmsg m (List.mem_append_right _ hm)
      · exact hm
    · exact fun m hm => hmsg m (List.mem_append_left _ hm)
    · rw [h2]; exact hq
  · -- done
    obtain ⟨hk, hmsg, _⟩ := hph
    rw [feed_finished cfg n st.bwd st.snd (by simp [Sender.finished, hp])]
    exact finishTick_eot cfg n data st _ timer handOut hh hd he hr hk (Or.inr hp)
      (fun m hm => hmsg m (List.mem_append_right _ hm)) (fun m hm => hmsg m (List.mem_append_left _ hm)) hq

/-- A receiver tick keeps the invariant. -/
theorem inv_receiver (st : Sys α) (timer : Bool) (h : Inv cfg n data st) :
    Inv cfg n data (st.receiverTick data timer) := by
  obtain ⟨hex, hd, he, hr, hdn, hq, hns, hph⟩ := h
  unfold Sys.receiverTick
  unfold PhaseInv at hph
  cases hp : st.snd.phase <;> simp only [hp] at hph
  · -- data: the receiver sees copies of the current block only
    obtain ⟨hcur, hrun, hmsg, hopen, hcase⟩ := hph
    have hfwd : ∀ m ∈ st.fwd, m = .blk st.snd.cur := fun m hm => hmsg m (List.mem_append_left _ hm)
    have htimer : ∀ (r : Receiver α), r.phase = .running → ∀ x ∈ (if timer then r.timer else []), x = .nak := by
      intro r hr x hx
      cases timer <;> simp [Receiver.timer, hr] at hx; exact hx
    have hph' : ∀ (r : Receiver α) (b : List Resp), r.phase = .running →
        (r.delivered.length = st.snd.cur ∧ (∀ x ∈ b, x = .nak) ∨
          r.delivered.length = st.snd.cur + 1 ∧ st.snd.queued = false ∧ AcksThenNaks b) →
        PhaseInv n { st with rcv := r, fwd := [], bwd := b } := by
      intro r b hr hc
      unfold PhaseInv
      simp only [hp]
      exact ⟨hcur, hr, fun m hm => hmsg m (List.mem_append_right _ (by simpa using hm)), hopen, hc⟩
    rcases hcase with ⟨hk, hnaks⟩ | ⟨hk, hqf, hat⟩
    · cases hf : st.fwd with
      | nil =>
        simp only [Receiver.feed, List.append_nil]
        refine ⟨Or.inl rfl, hd, he, hr, hdn, fun _ => rfl, hns, hph' _ _ hrun (Or.inl ⟨hk, ?_⟩)⟩
        intro x hx
        rcases List.mem_append.mp hx with hx | hx
        · exact hnaks x hx
        · exact htimer _ hrun x hx
      | cons m ms =>
        have hm0 : m = .blk st.snd.cur := hfwd m (by simp [hf])
        subst hm0
        have hb0 : st.bwd = [] := by
          rcases hex with hex | hex
          · simp [hf] at hex
          · exact hex
        have hqf : st.snd.queued = false := by
          cases hqq : st.snd.queued
          · rfl
          · have := hq hqq; simp [hf] at this
        have hacc : st.rcv.onMsg data (.blk st.snd.cur) =
            (st.rcv.accept (data st.snd.cur), [.ack]) := by
          have : wireNum st.snd.cur = st.rcv.expected := by simp [wireNum, he, hk]
          simp [Receiver.onMsg, Receiver.onBlock, this]
          rfl
        have hrun' : (st.rcv.accept (data st.snd.cur)).phase = .running := by
          simpa [Receiver.accept] using hrun
        obtain ⟨h1, h2, h3, h4⟩ := rfeed_dups data st.snd.cur ms (st.rcv.accept (data st.snd.cur)) hrun'
          (fun x hx => hfwd x (by simp [hf, hx])) (by simp only [Receiver.accept, he, hk]; omega)
        simp only [Receiver.feed, hrun, hacc, hb0, List.nil_append]
        generalize (st.rcv.accept (data st.snd.cur)).feed data ms = q at h1 h2 h3 h4
        have hq3 : q.1.phase = .running := h4.trans hrun'
        rw [h1]
        refine ⟨Or.inl rfl, ?_, ?_, by simp [hq3], by simp [hq3], fun _ => rfl, hns,
          hph' _ _ hq3 (Or.inr ⟨?_, hqf, ?_⟩)⟩
        · rw [h2]
          simp only [Receiver.accept, List.length_append, List.length_singleton, List.range_succ,
            List.map_append, List.map_singleton]
          rw [← hd, hk]
        · rw [h3, h2]
          simp only [Receiver.accept, List.length_append, List.length_singleton, he]; omega
        · rw [h2]; simp [Receiver.accept, hk]
        · apply acksThenNaks_append _ _ (acksThenNaks_acks _ (fun x hx => ?_)) (htimer _ hq3)
          simp only [List.mem_append, List.mem_singleton, List.mem_replicate] at hx
          rcases hx with hx | hx
          · exact hx
          · exact hx.2
    · -- the receiver already has the block: duplicates are ACKed
      obtain ⟨h1, h2, h3, h4⟩ := rfeed_dups data st.snd.cur st.fwd st.rcv hrun hfwd (by omega)
      generalize st.rcv.feed data st.fwd = q at h1 h2 h3 h4
      have hq3 : q.1.phase = .running := h4.trans hrun
      dsimp only
      rw [h1]
      refine ⟨Or.inl rfl, by rw [h2]; exact hd, by rw [h3, h2]; exact he, by simp [hq3], by simp [hq3],
        fun _ => rfl, hns, hph' _ _ hq3 (Or.inr ⟨by rw [h2]; exact hk, hqf, ?_⟩)⟩
      rcases hex with hex | hex
      · simp only [hex, List.length_nil, List.replicate_zero, List.append_nil]
        exact acksThenNaks_append _ _ hat (htimer _ hq3)
      · simp only [hex, List.nil_append]
        exact acksThenNaks_append _ _ (acksThenNaks_acks _ (fun x hx => (List.mem_replicate.mp hx).2))
          (htimer _ hq3)
  all_goals first
    | exact hph.elim
    | (-- EOT or done: the receiver sees EOTs only
       obtain ⟨hk, hmsg, hnc⟩ := hph
       obtain ⟨h1, h2, h3, h4⟩ := rfeed_eots data st.fwd st.rcv hr
         (fun m hm => hmsg m (List.mem_append_left _ hm))
       refine ⟨Or.inl rfl, by rw [h1]; exact hd, by rw [h2, h1]; exact he, h3,
         fun _ => by rw [h1]; exact hk, fun _ => rfl, hns, ?_⟩
       unfold PhaseInv
       simp only [hp]
       refine ⟨by rw [h1]; exact hk, fun m hm => hmsg m (List.mem_append_right _ (by simpa using hm)),
         fun x hx => ?_⟩
       rcases List.mem_append.mp hx with hx | hx
       · rcases List.mem_append.mp hx with hx | hx
         · exact hnc x hx
         · exact h4 x hx
       · cases timer <;> cases hph1 : (st.rcv.feed data st.fwd).1.phase <;>
           simp_all [Receiver.timer])

theorem inv_step (hrule : cfg.rule = .perBlock) (hstale : cfg.dropStale = true ∨ cfg.deferral = false)
    {st st' : Sys α} (h : Inv cfg n data st) (hs : Step cfg n data st st') : Inv cfg n data st' := by
  cases hs with
  | sender timer handOut hh => exact inv_sender cfg n data hrule hstale st timer handOut hh h
  | receiver timer => exact inv_receiver cfg n data st timer h
  | dropFwd i => exact inv_faultFwd cfg n data st (·.eraseIdx i) (fun _ _ => mem_eraseIdx) rfl h
  | dropBwd i =>
    exact inv_faultBwd cfg n data st (·.eraseIdx i) (fun _ _ => mem_eraseIdx) rfl
      (fun l => acksThenNaks_eraseIdx l i) h
  | dupFwd i => exact inv_faultFwd cfg n data st (dupAt · i) (fun l => mem_dupAt l i) (dupAt_nil i) h
  | dupBwd i =>
    exact inv_faultBwd cfg n data st (dupAt · i) (fun l => mem_dupAt l i) (dupAt_nil i)
      (fun l => acksThenNaks_dupAt l i) h

theorem inv_reach (hrule : cfg.rule = .perBlock) (hstale : cfg.dropStale = true ∨ cfg.deferral = false)
    {st : Sys α} (h : Reach cfg n data st) : Inv cfg n data st := by
  induction h with
  | init => exact inv_init cfg n data
  | step _ hs ih => exact inv_step cfg n data hrule hstale ih hs

theorem safe_of_inv {st : Sys α} (h : Inv cfg n data st) : Safe n data st := by
  refine ⟨h.deliv, ?_, h.doneAll⟩
  have hph := h.phase
  unfold PhaseInv at hph
  split at hph
  · rcases hph.2.2.2.2 with ⟨hk, _⟩ | ⟨hk, _⟩ <;> omega
  · exact Nat.le_of_eq hph.1
  · exact Nat.le_of_eq hph.1
  · exact hph.elim

/-- **Safety.** With one ACK per handed-out block, and a retransmission that
is still waiting in `out` dropped when the sender moves on (or no tick ever
skipping `take_output`), the receiver holds blocks `0 … k-1` of the file in
order in every reachable state, and the whole file once it has finished. -/
theorem safety (hrule : cfg.rule = .perBlock) (hstale : cfg.dropStale = true ∨ cfg.deferral = false)
    {st : Sys α} (h : Reach cfg n data st) : Safe n data st :=
  safe_of_inv cfg n data (inv_reach cfg n data hrule hstale h)

/-- No block twice: with distinct blocks the delivered list has no duplicate. -/
theorem delivered_nodup (hrule : cfg.rule = .perBlock) (hstale : cfg.dropStale = true ∨ cfg.deferral = false)
    (hinj : ∀ i j, data i = data j → i = j) {st : Sys α} (h : Reach cfg n data st) :
    st.rcv.delivered.Nodup := by
  rw [(safety cfg n data hrule hstale h).1]
  exact (List.pairwise_map.mpr (List.nodup_range.imp fun hne heq => hne (hinj _ _ heq)))

/-- The safety theorem for the rule with stale retransmissions dropped. -/
theorem safety_fixed (deferral : Bool) {st : Sys α}
    (h : Reach { rule := .perBlock, dropStale := true, deferral := deferral } n data st) :
    Safe n data st :=
  safety _ n data rfl (Or.inl rfl) h

/-- The safety theorem for `sender.rs` as it is, when every tick takes the
output. -/
theorem safety_ackOpenOnly_without_deferral {st : Sys α}
    (h : Reach { Config.ackOpenOnly with deferral := false } n data st) : Safe n data st :=
  safety _ n data rfl (Or.inr rfl) h

end Proof

/-! ## Counterexamples -/

/-- One move of a scripted run. -/
inductive Label where
  | snd (timer handOut : Bool)
  | rcv (timer : Bool)
  | dropF (i : Nat)
  | dropB (i : Nat)
  | dupF (i : Nat)
  | dupB (i : Nat)
  deriving Repr, DecidableEq

def Label.apply {α : Type} (cfg : Config) (n : Nat) (data : Nat → α) : Label → Sys α → Option (Sys α)
  | .snd timer handOut, st =>
    if handOut = true ∨ cfg.deferral = true then some (st.senderTick cfg n timer handOut) else none
  | .rcv timer, st => some (st.receiverTick data timer)
  | .dropF i, st => some { st with fwd := st.fwd.eraseIdx i }
  | .dropB i, st => some { st with bwd := st.bwd.eraseIdx i }
  | .dupF i, st => some { st with fwd := dupAt st.fwd i }
  | .dupB i, st => some { st with bwd := dupAt st.bwd i }

def runLabels {α : Type} (cfg : Config) (n : Nat) (data : Nat → α) : List Label → Sys α → Option (Sys α)
  | [], st => some st
  | l :: ls, st => (l.apply cfg n data st).bind (runLabels cfg n data ls)

theorem runLabels_reach {α : Type} (cfg : Config) (n : Nat) (data : Nat → α) :
    ∀ (ls : List Label) (st st' : Sys α), Reach cfg n data st → runLabels cfg n data ls st = some st' →
      Reach cfg n data st'
  | [], st, st', h, hr => by simp [runLabels] at hr; exact hr ▸ h
  | l :: ls, st, st', h, hr => by
    simp only [runLabels] at hr
    cases ha : l.apply cfg n data st with
    | none => simp [ha] at hr
    | some st1 =>
      rw [ha, Option.bind_some] at hr
      refine runLabels_reach cfg n data ls st1 st' (Reach.step h ?_) hr
      cases l with
      | snd timer handOut =>
        simp only [Label.apply] at ha
        split at ha
        · rename_i hh; cases ha; exact Step.sender st timer handOut hh
        · cases ha
      | rcv timer => cases ha; exact Step.receiver st timer
      | dropF i => cases ha; exact Step.dropFwd st i
      | dropB i => cases ha; exact Step.dropBwd st i
      | dupF i => cases ha; exact Step.dupFwd st i
      | dupB i => cases ha; exact Step.dupBwd st i

/-- A scripted run from the start that ends in an unsafe state. -/
def violates (cfg : Config) (n : Nat) (ls : List Label) : Bool :=
  match runLabels cfg n id ls (Sys.init n) with
  | some st => !decide (Safe n id st)
  | none => false

theorem unsafe_of_violates (cfg : Config) (n : Nat) (ls : List Label) (h : violates cfg n ls = true) :
    ∃ st, Reach cfg n id st ∧ ¬ Safe n id st := by
  unfold violates at h
  split at h
  · rename_i st hst
    exact ⟨st, runLabels_reach cfg n id ls _ st Reach.init hst, by simpa using h⟩
  · cases h

/-- The run against the original rule: block 0 goes out twice (the timer
fired before its ACK was read), both copies are ACKed, the sender takes both
ACKs, so it moves past block 1 at once; block 1 is lost on the line, and
the receiver closes the file after the repeated EOT with block 0 only. -/
def originalTrace : List Label :=
  [.snd false true, .snd true true, .rcv false, .snd false true, .dropF 0,
    .rcv false, .snd false true, .rcv false]

/-- The original rule (any ACK in the data state advances) lets the receiver
finish a 2-block file with one block, even when every tick takes its output. -/
theorem original_rule_unsafe :
    ∃ st, Reach { Config.original with deferral := false } 2 id st ∧ ¬ Safe 2 id st :=
  unsafe_of_violates _ 2 originalTrace (by decide)

/-- The same run is possible for the original sender as it was deployed. -/
theorem original_rule_unsafe' : ∃ st, Reach Config.original 2 id st ∧ ¬ Safe 2 id st :=
  unsafe_of_violates _ 2 originalTrace (by decide)

/-- The per-block rule passes this run: the second ACK of the burst is ignored. -/
theorem current_rule_passes_original_trace :
    violates { Config.ackOpenOnly with deferral := false } 2 originalTrace = false := by decide

/-- The run against `sender.rs` as it is: the timer resends block 0 while
`take_output` is skipped, so the copy waits in `out`; the ACK of the first copy
moves the sender to block 1, which is queued behind the stale copy; block 1
is lost, the receiver ACKs the stale copy as a duplicate, `ack_open` (opened
when block 1 went out) takes that ACK for block 1, and EOT follows. -/
def rustTrace : List Label :=
  [.snd false true, .snd true false, .rcv false, .snd false true, .dropF 1,
    .rcv false, .snd false true, .rcv false, .snd false true, .rcv false]

theorem current_rule_unsafe_with_deferral : ∃ st, Reach Config.ackOpenOnly 2 id st ∧ ¬ Safe 2 id st :=
  unsafe_of_violates _ 2 rustTrace (by decide)

/-- With stale retransmissions dropped the same run is safe. -/
theorem fixed_rule_passes_rust_trace :
    violates Config.rust 2 rustTrace = false := by decide

/-- `sender.rs` after the fix keeps the safety property in every run. -/
theorem safety_rust {α : Type} (n : Nat) (data : Nat → α) {st : Sys α} (h : Reach Config.rust n data st) :
    Safe n data st :=
  safety _ n data rfl (Or.inl rfl) h

/-! ## Scripts for the conformance vectors -/

/-- What the receiver gets in a scripted test: a block with a number and a
payload id, or EOT. -/
inductive RIn where
  | blk (num payload : Nat)
  | eot
  deriving Repr, DecidableEq

/-- Feeds the inputs one by one (as `Transfer::feed` does) and records the
responses to each; a finished receiver takes nothing. -/
def runReceiver : Receiver Nat → List RIn → List (List Resp) × Receiver Nat
  | r, [] => ([], r)
  | r, i :: is =>
    let p : Receiver Nat × List Resp :=
      match r.phase, i with
      | .running, .blk num payload => r.onBlock num payload
      | .running, .eot => r.onEot
      | _, _ => (r, [])
    let q := runReceiver p.1 is
    (p.2 :: q.1, q.2)

/-- What the sender gets in a scripted test. -/
inductive SOp where
  | ack
  | nak
  /-- `poll` after the block timeout. -/
  | timer
  /-- `take_output`. -/
  | take
  deriving Repr, DecidableEq

/-- Runs the sender over the operations and records what each
`take` hands out. -/
def runSender (cfg : Config) (n : Nat) : Sender → List SOp → List (List Msg) × Sender
  | s, [] => ([], s)
  | s, op :: ops =>
    match op with
    | .ack => runSender cfg n (s.feed cfg n [.ack]) ops
    | .nak => runSender cfg n (s.feed cfg n [.nak]) ops
    | .timer => runSender cfg n s.timer ops
    | .take =>
      let q := runSender cfg n s.handOut ops
      (s.out :: q.1, q.2)

end Formal.StopAndWait
