import Formal

/-!
# Conformance vectors

`lake exe vectors [DIR]` writes the outputs of the Lean definitions as JSON to
`DIR` (default `vectors`), one vector per line, for the Rust tests in
`crates/rs-term-core/src/transfer/zmodem/lean_vectors.rs`,
`crates/rs-term-core/src/transfer/lean_vectors.rs` and
`crates/rs-term-core/src/session/lean_vectors.rs` to compare against.
-/

open Formal

namespace Json

def str (s : String) : String := "\"" ++ s ++ "\""
def bool (b : Bool) : String := if b then "true" else "false"
def nat (n : Nat) : String := toString n
def list (xs : List String) : String := "[" ++ ", ".intercalate xs ++ "]"
def bytes (xs : List UInt8) : String := list (xs.map (nat ·.toNat))
def obj (kvs : List (String × String)) : String :=
  "{" ++ ", ".intercalate (kvs.map fun (k, v) => str k ++ ": " ++ v) ++ "}"
def opt (o : Option String) : String := o.getD "null"

/-- A document: a header object, then one entry per line in each array. -/
def doc (source : String) (arrays : List (String × List String)) : String :=
  let parts := arrays.map fun (k, items) =>
    str k ++ ": [\n" ++ ",\n".intercalate items ++ "\n]"
  "{" ++ str "source" ++ ": " ++ str source ++ ",\n" ++ ",\n".intercalate parts ++ "\n}\n"

end Json

/-! ## ZDLE -/

namespace ZdleVectors

open Zdle

def u8s (xs : List Nat) : List UInt8 := xs.map UInt8.ofNat

/-- 64 bytes from a small LCG. -/
def lcg (n : Nat) : List UInt8 := Id.run do
  let mut x := 12345
  let mut out := []
  for _ in [0:n] do
    x := (x * 1103515245 + 12345) % 2147483648
    out := out ++ [UInt8.ofNat (x / 65536)]
  return out

def multi : List (List UInt8) :=
  [ u8s [0x40, 0x0d], u8s [0xc0, 0x8d], u8s [0x40, 0x40, 0x0d, 0x8d], u8s [0x0d, 0x40, 0x0d],
    u8s [0x40, 0x18, 0x0d], u8s [0x18, 0x18, 0x18], u8s [0x10, 0x11, 0x13, 0x90, 0x91, 0x93, 0x98],
    u8s [0x00, 0x0d], u8s [0x80, 0x0d], u8s [0x7f, 0xff, 0x7f], u8s [0x2a, 0x2a, 0x18, 0x42],
    u8s [0x68, 0x69, 0x6a, 0x6b, 0x6c, 0x6d], "hello\r\nworld@\r".toUTF8.toList,
    (List.range 256).map UInt8.ofNat, ((List.range 256).map UInt8.ofNat).reverse, lcg 64 ]

def opts : List Opts :=
  [false, true].flatMap fun e => [0x00, 0x40, 0xc0].map fun l => { escctl := e, last := l }

def escapeEntry (o : Opts) (xs : List UInt8) : String :=
  Json.obj [("escctl", Json.bool o.escctl), ("last", Json.nat o.last.toNat),
    ("input", Json.bytes xs), ("output", Json.bytes (escape o xs))]

def unescapeEntry (esc : Bool) (b : UInt8) : String :=
  let (next, u) := unescapeStep esc b
  let (kind, value) : String × Option Nat := match u with
    | .skip => ("skip", none)
    | .byte v => ("byte", some v.toNat)
    | .done e => ("end", some e.toNat)
    | .bad => ("bad", none)
  Json.obj [("esc", Json.bool esc), ("byte", Json.nat b.toNat), ("next_esc", Json.bool next),
    ("kind", Json.str kind), ("value", Json.opt (value.map Json.nat))]

def document : String :=
  let inputs := (List.range 256).map (fun i => [UInt8.ofNat i]) ++ multi
  Json.doc "formal/Formal/Zdle.lean"
    [ ("escape", opts.flatMap fun o => inputs.map (escapeEntry o)),
      ("unescape", [false, true].flatMap fun e => (List.range 256).map fun i => unescapeEntry e (UInt8.ofNat i)) ]

end ZdleVectors

/-! ## XMODEM -/

namespace XmodemVectors

open StopAndWait

def resp : Resp → String
  | .ack => Json.str "ACK"
  | .nak => Json.str "NAK"
  | .can => Json.str "CAN"

def packet : Msg → String
  | .blk i => Json.nat (wireNum i)
  | .eot => Json.str "EOT"

def sphase : SPhase → String
  | .data => "data"
  | .eot => "eot"
  | .done => "done"
  | .failed => "failed"

def rphase : RPhase → String
  | .running => "running"
  | .done => "done"
  | .failed => "failed"

def op : SOp → String
  | .ack => Json.str "ack"
  | .nak => Json.str "nak"
  | .timer => Json.str "timer"
  | .take => Json.str "take"

/-- A sender script: blocks in the file, operations after the start
character. -/
structure SenderCase where
  name : String
  blocks : Nat
  ops : List SOp

def senderCases : List SenderCase :=
  let ackTake : List SOp := [.ack, .take]
  [ ⟨"in order", 2, [.take, .ack, .take, .ack, .take, .ack]⟩,
    ⟨"empty file", 0, [.take, .ack, .take]⟩,
    ⟨"ACK before the block went out is ignored", 2, [.ack, .take, .ack, .take, .ack, .take, .ack]⟩,
    ⟨"two ACKs in one read after a retransmission", 3,
      [.take, .timer, .take, .ack, .ack, .take, .ack, .take, .ack, .take, .ack]⟩,
    ⟨"a duplicate ACK after the next block went out", 3, [.take, .timer, .take, .ack, .take, .ack, .take]⟩,
    ⟨"a retransmission left in the output", 2, [.take, .timer, .ack, .take, .ack, .take, .nak, .take, .ack]⟩,
    ⟨"NAK and timer resend", 1, [.take, .nak, .take, .timer, .take, .ack, .take, .nak, .take, .timer, .take, .ack]⟩,
    ⟨"block numbers wrap", 300, .take :: (List.replicate 301 ackTake).flatten ++ [.ack]⟩ ]

def senderEntry (c : SenderCase) : String :=
  let (takes, s) := runSender Config.rust c.blocks (Sender.init c.blocks) c.ops
  Json.obj [("name", Json.str c.name), ("blocks", Json.nat c.blocks), ("ops", Json.list (c.ops.map op)),
    ("takes", Json.list (takes.map fun t => Json.list (t.map packet))), ("phase", Json.str (sphase s.phase))]

structure ReceiverCase where
  name : String
  inputs : List RIn

def blocks (nums : List Nat) : List RIn := nums.map fun i => .blk ((i + 1) % 256) (i % 26)

def receiverCases : List ReceiverCase :=
  [ ⟨"in order", blocks [0, 1, 2] ++ [.eot, .eot]⟩,
    ⟨"duplicates are ACKed, not stored", [.blk 1 0, .blk 1 0, .blk 2 1, .blk 2 1, .eot, .eot]⟩,
    ⟨"out of sequence cancels", [.blk 1 0, .blk 3 2, .blk 2 1]⟩,
    ⟨"block 0 first is a duplicate", [.blk 0 7, .blk 1 0, .eot, .eot]⟩,
    ⟨"a block clears the first EOT", [.eot, .blk 1 0, .eot, .blk 2 1, .eot, .eot]⟩,
    ⟨"a duplicate block clears the first EOT too", [.blk 1 0, .eot, .blk 1 0, .eot, .eot]⟩,
    ⟨"block 255 first cancels", [.blk 255 3]⟩,
    ⟨"numbers wrap", blocks (List.range 300) ++ [.eot, .eot]⟩,
    ⟨"duplicate across the wrap", blocks (List.range 256) ++ [.blk 0 21, .blk 1 22, .eot, .eot]⟩,
    ⟨"nothing after the end", [.blk 1 0, .eot, .eot, .blk 2 1, .eot]⟩ ]

def rin : RIn → String
  | .blk num payload => Json.list [Json.nat num, Json.nat payload]
  | .eot => Json.str "EOT"

def receiverEntry (c : ReceiverCase) : String :=
  let (outs, r) := runReceiver Receiver.init c.inputs
  Json.obj [("name", Json.str c.name), ("inputs", Json.list (c.inputs.map rin)),
    ("responses", Json.list (outs.map fun o => Json.list (o.map resp))),
    ("delivered", Json.list (r.delivered.map Json.nat)), ("phase", Json.str (rphase r.phase))]

def document : String :=
  Json.doc "formal/Formal/StopAndWait.lean"
    [("sender", senderCases.map senderEntry), ("receiver", receiverCases.map receiverEntry)]

end XmodemVectors

/-! ## Link -/

namespace LinkVectors

open Link

def state (s : St) : String :=
  Json.obj [("link", Json.str s.link.name), ("reason", Json.opt (s.link.reason?.map (Json.str ·.name))),
    ("wait", Json.opt (s.wait.map Json.bool)), ("reconnect", Json.bool s.reconnect)]

def document : String :=
  Json.doc "formal/Formal/Link.lean"
    [("transitions", allStates.flatMap fun s => allEvents.map fun e =>
      Json.obj [("from", state s), ("event", Json.str e.name), ("to", state (step s e))])]

end LinkVectors

def main (args : List String) : IO Unit := do
  let dir : System.FilePath := args.headD "vectors"
  IO.FS.createDirAll dir
  for (name, text) in [("zdle.json", ZdleVectors.document), ("xmodem.json", XmodemVectors.document),
      ("link.json", LinkVectors.document)] do
    IO.FS.writeFile (dir / name) text
    IO.println s!"wrote {dir / name}"
