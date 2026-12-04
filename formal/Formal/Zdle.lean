/-!
# ZMODEM ZDLE escaping

A model of the byte escaping in
`crates/rs-term-core/src/transfer/zmodem/frame.rs`:

* `encodeByte` / `escape` mirror `Encoder::push` (one byte, with the encoder's
  `escctl` flag and its `last` byte for the CR-after-`@` rule);
* `unescapeStep` / `unescape` mirror `Decoder::unescape` (one byte, with the
  decoder's `esc` flag), run over the data bytes of a subpacket.

Theorems:

* `unescape_escape`: decoding what the encoder sent gives the input back, for
  every input and every option combination;
* `escape_unsafe_cons` / `escape_safe_cons`: the encoder escapes exactly the
  bytes of the must-escape set (`lineUnsafe`): such a byte goes out as `ZDLE`
  immediately followed by its escape code, every other byte goes out as is;
* `escape_wireOk` / `escape_unsafe_is_zdle`: on the wire, every byte that is in
  the must-escape set (in its context) is a `ZDLE` that introduces an escape,
  i.e. it is immediately followed by an escape code that is itself safe.

The per-byte facts are checked by `decide` over all 256 bytes (the kernel
evaluates them; nothing is evaluated natively).
-/

namespace Formal.Zdle

/-- `ZDLE` (also CAN), `frame.rs`. -/
def ZDLE : UInt8 := 0x18
/-- `DLE`, `frame.rs`. -/
def DLE : UInt8 := 0x10
/-- `XON`, `frame.rs`. -/
def XON : UInt8 := 0x11
/-- `XOFF`, `frame.rs`. -/
def XOFF : UInt8 := 0x13
/-- `ZRUB0` (`'l'`): the escaped form of 0x7f, `frame.rs`. -/
def ZRUB0 : UInt8 := 0x6c
/-- `ZRUB1` (`'m'`): the escaped form of 0xff, `frame.rs`. -/
def ZRUB1 : UInt8 := 0x6d
/-- `ZCRCE` (`'h'`), the first subpacket end, `frame.rs`. -/
def ZCRCE : UInt8 := 0x68
/-- `ZCRCW` (`'k'`), the last subpacket end, `frame.rs`. -/
def ZCRCW : UInt8 := 0x6b

/-- The encoder state that escaping depends on: `Encoder::escctl` (the peer
asked for ESCCTL) and `Encoder::last` (the last byte sent, for the telnet rule
that escapes CR after `@`). -/
structure Opts where
  escctl : Bool
  last : UInt8
  deriving Repr, DecidableEq

/-- `self.last & 0x7f == b'@'` in `Encoder::push`. -/
def atSign (last : UInt8) : Bool := last &&& 0x7f == 0x40

/-- The wire form of one input byte: sent as is, or `ZDLE` followed by the
escape code. -/
inductive Tok where
  | raw (b : UInt8)
  | esc (c : UInt8)
  deriving Repr, DecidableEq

/-- The bytes a token puts on the wire. -/
def Tok.bytes : Tok → List UInt8
  | .raw b => [b]
  | .esc c => [ZDLE, c]

/-- The byte `Encoder::push` keeps in `last` (its `sent`): the last wire byte
of the token. -/
def Tok.sent : Tok → UInt8
  | .raw b => b
  | .esc c => c

/-- `Encoder::push` (`frame.rs`) with `afterAt = atSign last`, its match arms in
order:

1. `ZDLE | DLE | XON | XOFF | 0x90 | 0x91 | 0x93` → `ZDLE, b ^ 0x40`;
2. `0x0d | 0x8d` after `@` → `ZDLE, b ^ 0x40`;
3. `0x7f` under ESCCTL → `ZDLE, ZRUB0`;
4. `0xff` under ESCCTL → `ZDLE, ZRUB1`;
5. any control character (`b & 0x60 == 0`) under ESCCTL → `ZDLE, b ^ 0x40`;
6. otherwise the byte itself. -/
def encodeAt (escctl afterAt : Bool) (b : UInt8) : Tok :=
  if b == ZDLE || b == DLE || b == XON || b == XOFF || b == 0x90 || b == 0x91 || b == 0x93 then
    .esc (b ^^^ 0x40)
  else if (b == 0x0d || b == 0x8d) && afterAt then .esc (b ^^^ 0x40)
  else if b == 0x7f && escctl then .esc ZRUB0
  else if b == 0xff && escctl then .esc ZRUB1
  else if escctl && b &&& 0x60 == 0 then .esc (b ^^^ 0x40)
  else .raw b

/-- `Encoder::push` for one byte given the encoder's `escctl` and `last`. -/
def encodeByte (escctl : Bool) (last b : UInt8) : Tok := encodeAt escctl (atSign last) b

/-- `Encoder::push` over a run of bytes (a subpacket's data, or a binary
header's bytes and CRC), threading `last` from byte to byte. -/
def escape (o : Opts) : List UInt8 → List UInt8
  | [] => []
  | b :: bs =>
    let t := encodeByte o.escctl o.last b
    t.bytes ++ escape { o with last := t.sent } bs

/-- What the encoder leaves in `last` after `escape`. -/
def escapeLast (o : Opts) : List UInt8 → UInt8
  | [] => o.last
  | b :: bs => escapeLast { o with last := (encodeByte o.escctl o.last b).sent } bs

/-- `Unescaped` in `frame.rs`. -/
inductive Unesc where
  | skip
  | byte (b : UInt8)
  | done (e : UInt8)
  | bad
  deriving Repr, DecidableEq

/-- `Decoder::unescape` (`frame.rs`): one byte with the decoder's `esc` flag;
returns the new flag and the outcome. After `ZDLE`: a subpacket end
(`ZCRCE..=ZCRCW`), `ZRUB0` / `ZRUB1`, `b ^ 0x40` when `b & 0x60 == 0x40`, else
a bad escape. Without: `ZDLE` starts an escape, XON / XOFF and their high-bit
forms are dropped (flow control), anything else is data. -/
def unescapeStep (esc : Bool) (b : UInt8) : Bool × Unesc :=
  if esc then
    (false,
      if ZCRCE ≤ b && b ≤ ZCRCW then .done b
      else if b == ZRUB0 then .byte 0x7f
      else if b == ZRUB1 then .byte 0xff
      else if b &&& 0x60 == 0x40 then .byte (b ^^^ 0x40)
      else .bad)
  else if b == ZDLE then (true, .skip)
  else if b == XON || b == XOFF || b == 0x91 || b == 0x93 then (false, .skip)
  else (false, .byte b)

/-- `Decoder::unescape` run over data bytes as `Decoder::data_byte` does:
skipped bytes vanish, data bytes are collected; a subpacket end, a bad escape
or a dangling `ZDLE` is `none` (no plain data run). -/
def unescapeAux : Bool → List UInt8 → Option (List UInt8)
  | esc, [] => if esc then none else some []
  | esc, b :: bs =>
    match unescapeStep esc b with
    | (e, .skip) => unescapeAux e bs
    | (e, .byte v) => (unescapeAux e bs).map (v :: ·)
    | (_, .done _) => none
    | (_, .bad) => none

/-- Decoding from the start of a subpacket (`esc` clear). -/
def unescape (bs : List UInt8) : Option (List UInt8) := unescapeAux false bs

/-- The must-escape set, as the comment on `Encoder::push` states it: bytes the
line could mangle. `ZDLE`, DLE, XON, XOFF and their high-bit forms (0x90, 0x91,
0x93; like lrzsz, 0x98 is not special), CR / 0x8d right after `@` (`afterAt`, the
telnet escape), and under ESCCTL every control character (`b & 0x60 == 0`)
and 0x7f / 0xff. -/
def lineUnsafeAt (escctl afterAt : Bool) (b : UInt8) : Bool :=
  b == ZDLE || b == DLE || b == XON || b == XOFF || b == 0x90 || b == 0x91 || b == 0x93 ||
    ((b == 0x0d || b == 0x8d) && afterAt) ||
    (escctl && (b &&& 0x60 == 0 || b == 0x7f || b == 0xff))

/-- The must-escape set after the wire byte `prev`. -/
def lineUnsafe (escctl : Bool) (prev b : UInt8) : Bool := lineUnsafeAt escctl (atSign prev) b

/-- A byte the decoder turns back into data after `ZDLE`. -/
def isEscCode (c : UInt8) : Bool := c == ZRUB0 || c == ZRUB1 || c &&& 0x60 == 0x40

/-- The wire grammar: a `ZDLE` is always followed by an escape code that is not
itself in the must-escape set; every other byte is outside the must-escape set
for the byte before it (`prev`; at the start, the encoder's `last`). -/
def wireOk (escctl : Bool) : UInt8 → List UInt8 → Bool
  | _, [] => true
  | prev, b :: rest =>
    if b == ZDLE then
      match rest with
      | c :: rest' => isEscCode c && !lineUnsafe escctl b c && wireOk escctl c rest'
      | [] => false
    else !lineUnsafe escctl prev b && wireOk escctl b rest

/-! ## Per-byte facts (checked for all 2 × 2 × 256 cases by `decide`) -/

/-- Every token decodes to the byte it encodes. -/
def tokDecodes (t : Tok) (b : UInt8) : Bool :=
  match t with
  | .raw x => unescapeStep false x == (false, .byte b)
  | .esc c => unescapeStep false ZDLE == (true, .skip) && unescapeStep true c == (false, .byte b)

theorem encodeAt_decodes : ∀ (escctl afterAt : Bool) (b : UInt8), tokDecodes (encodeAt escctl afterAt b) b = true := by
  decide

/-- What the wire grammar needs of a token. -/
def tokWire (escctl afterAt : Bool) (t : Tok) : Bool :=
  match t with
  | .raw x => x != ZDLE && !lineUnsafeAt escctl afterAt x
  | .esc c => isEscCode c && !lineUnsafeAt escctl false c

theorem encodeAt_wire : ∀ (escctl afterAt : Bool) (b : UInt8), tokWire escctl afterAt (encodeAt escctl afterAt b) = true := by
  decide

/-- `encodeAt` escapes exactly the must-escape set: an escape for a byte in it,
the byte itself for any other. -/
def tokExact (escctl afterAt : Bool) (b : UInt8) (t : Tok) : Bool :=
  match t with
  | .raw x => x == b && !lineUnsafeAt escctl afterAt b
  | .esc _ => lineUnsafeAt escctl afterAt b

theorem encodeAt_exact :
    ∀ (escctl afterAt : Bool) (b : UInt8), tokExact escctl afterAt b (encodeAt escctl afterAt b) = true := by
  decide

theorem atSign_zdle : atSign ZDLE = false := by decide

/-! ## Round trip -/

theorem unescapeAux_tok (escctl afterAt : Bool) (b : UInt8) (rest : List UInt8) :
    unescapeAux false ((encodeAt escctl afterAt b).bytes ++ rest) = (unescapeAux false rest).map (b :: ·) := by
  have h := encodeAt_decodes escctl afterAt b
  generalize encodeAt escctl afterAt b = t at h ⊢
  cases t with
  | raw x =>
    simp only [tokDecodes, beq_iff_eq] at h
    simp [Tok.bytes, unescapeAux, h]
  | esc c =>
    simp only [tokDecodes, Bool.and_eq_true, beq_iff_eq] at h
    simp [Tok.bytes, unescapeAux, h.1, h.2]

/-- Decoding what the encoder sent gives the input back. -/
theorem unescape_escape (o : Opts) (xs : List UInt8) : unescape (escape o xs) = some xs := by
  induction xs generalizing o with
  | nil => rfl
  | cons b bs ih =>
    simp only [unescape, escape, encodeByte]
    rw [unescapeAux_tok, ← unescape, ih]
    rfl

/-! ## The encoder escapes exactly the must-escape set -/

/-- A byte in the must-escape set goes out as `ZDLE` immediately followed by
its escape code `c`, which the decoder turns back into the byte. -/
theorem escape_unsafe_cons (o : Opts) (b : UInt8) (bs : List UInt8)
    (h : lineUnsafe o.escctl o.last b = true) :
    ∃ c, escape o (b :: bs) = ZDLE :: c :: escape { o with last := c } bs ∧
      unescapeStep true c = (false, .byte b) := by
  have hx := encodeAt_exact o.escctl (atSign o.last) b
  have hd := encodeAt_decodes o.escctl (atSign o.last) b
  simp only [lineUnsafe] at h
  simp only [escape, encodeByte]
  generalize encodeAt o.escctl (atSign o.last) b = t at hx hd ⊢
  cases t with
  | raw x =>
    simp only [tokExact, Bool.and_eq_true, Bool.not_eq_true'] at hx
    rw [hx.2] at h
    exact absurd h (by decide)
  | esc c =>
    simp only [tokDecodes, Bool.and_eq_true, beq_iff_eq] at hd
    exact ⟨c, rfl, hd.2⟩

/-- A byte outside the must-escape set goes out as is. -/
theorem escape_safe_cons (o : Opts) (b : UInt8) (bs : List UInt8)
    (h : lineUnsafe o.escctl o.last b = false) :
    escape o (b :: bs) = b :: escape { o with last := b } bs := by
  have hx := encodeAt_exact o.escctl (atSign o.last) b
  simp only [lineUnsafe] at h
  simp only [escape, encodeByte]
  generalize encodeAt o.escctl (atSign o.last) b = t at hx ⊢
  cases t with
  | raw x =>
    simp only [tokExact, Bool.and_eq_true, beq_iff_eq] at hx
    simp [Tok.bytes, Tok.sent, hx.1]
  | esc c =>
    simp only [tokExact] at hx
    rw [h] at hx
    exact absurd hx (by decide)

/-! ## The wire carries no unescaped must-escape byte -/

theorem wireOk_tok (escctl : Bool) (last b : UInt8) (rest : List UInt8)
    (h : wireOk escctl (encodeByte escctl last b).sent rest = true) :
    wireOk escctl last ((encodeByte escctl last b).bytes ++ rest) = true := by
  have hw := encodeAt_wire escctl (atSign last) b
  simp only [encodeByte] at h ⊢
  generalize encodeAt escctl (atSign last) b = t at hw h ⊢
  cases t with
  | raw x =>
    simp only [tokWire, Bool.and_eq_true, Bool.not_eq_true'] at hw
    have hz : (x == ZDLE) = false := by simpa using hw.1
    simp only [Tok.sent] at h
    simp only [Tok.bytes, List.singleton_append]
    rw [wireOk.eq_def]
    simp [hz, lineUnsafe, hw.2, h]
  | esc c =>
    simp only [tokWire, Bool.and_eq_true, Bool.not_eq_true'] at hw
    simp only [Tok.sent] at h
    simp only [Tok.bytes, List.cons_append, List.nil_append]
    rw [wireOk.eq_def]
    simp [lineUnsafe, atSign_zdle, hw.1, hw.2, h]

theorem escape_wireOk (o : Opts) (xs : List UInt8) : wireOk o.escctl o.last (escape o xs) = true := by
  induction xs generalizing o with
  | nil => rfl
  | cons b bs ih =>
    simp only [escape]
    exact wireOk_tok o.escctl o.last b _ (ih { o with last := (encodeByte o.escctl o.last b).sent })

/-- In a wire run that keeps the grammar, every byte that is in the must-escape
set for the byte before it (`(prev :: out)[i]`) is a `ZDLE` immediately
followed by an escape code. -/
theorem wireOk_unsafe_is_zdle (escctl : Bool) :
    ∀ (prev : UInt8) (out : List UInt8), wireOk escctl prev out = true →
      ∀ (i : Nat) (h : i < out.length),
        lineUnsafe escctl ((prev :: out)[i]'(by simp; omega)) out[i] = true →
          out[i] = ZDLE ∧ ∃ h' : i + 1 < out.length, isEscCode out[i + 1] = true
  | _, [], _, i, h, _ => absurd h (by simp)
  | prev, b :: rest, hw, i, h, hu => by
    rw [wireOk.eq_def] at hw
    by_cases hb : (b == ZDLE) = true
    · simp only [hb, ite_true] at hw
      cases rest with
      | nil => simp at hw
      | cons c rest' =>
        simp only [Bool.and_eq_true, Bool.not_eq_true'] at hw
        match i, h, hu with
        | 0, _, _ => exact ⟨beq_iff_eq.mp hb, by simp, hw.1.1⟩
        | 1, _, hu =>
          simp only [List.getElem_cons_succ, List.getElem_cons_zero] at hu
          rw [hw.1.2] at hu
          exact absurd hu (by decide)
        | j + 2, h, hu =>
          obtain ⟨h1, h2, h3⟩ := wireOk_unsafe_is_zdle escctl c rest' hw.2 j
            (by simp at h; omega) (by simpa using hu)
          exact ⟨by simpa using h1, by simp; omega, by simpa using h3⟩
    · simp only [hb, Bool.false_eq_true, ite_false, Bool.and_eq_true,
        Bool.not_eq_true'] at hw
      match i, h, hu with
      | 0, _, hu =>
        simp only [List.getElem_cons_zero] at hu
        rw [hw.1] at hu
        exact absurd hu (by decide)
      | j + 1, h, hu =>
        have := wireOk_unsafe_is_zdle escctl b rest hw.2 j (by simp at h; omega)
          (by simpa using hu)
        simpa using this
  termination_by _ out => out.length

/-- Every byte that `escape` puts on the wire and that is in the must-escape
set for the wire byte before it (`o.last` before the first) is a `ZDLE`
immediately followed by an escape code. -/
theorem escape_unsafe_is_zdle (o : Opts) (xs : List UInt8) (i : Nat)
    (h : i < (escape o xs).length)
    (hu : lineUnsafe o.escctl ((o.last :: escape o xs)[i]'(by simp; omega)) (escape o xs)[i] = true) :
    (escape o xs)[i] = ZDLE ∧ ∃ h' : i + 1 < (escape o xs).length, isEscCode (escape o xs)[i + 1] = true :=
  wireOk_unsafe_is_zdle o.escctl o.last (escape o xs) (escape_wireOk o xs) i h hu

end Formal.Zdle
