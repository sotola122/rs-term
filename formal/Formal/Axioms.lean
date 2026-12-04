import Lean
import Formal.Zdle
import Formal.StopAndWait
import Formal.Link

/-!
# Axiom check

Fails the build when any declaration under `Formal` depends on anything but
Lean's core axioms (`propext`, `Classical.choice`, `Quot.sound`): an
unfinished proof shows up as `sorryAx`, a natively evaluated `decide` as
`Lean.ofReduceBool`, and any added `axiom` under its own name.
-/

open Lean Elab Command

/-- Fails unless every declaration whose name starts with the given prefix
uses only Lean's core axioms; reports how many it checked. -/
elab "#assert_core_axioms_under " ns:ident : command => do
  let allowed := [``propext, ``Classical.choice, ``Quot.sound]
  let pre := ns.getId
  let names := (← getEnv).constants.toList.filterMap fun (name, _) =>
    if pre.isPrefixOf name then some name else none
  for name in names do
    for ax in ← liftCoreM (collectAxioms name) do
      unless allowed.contains ax do
        throwErrorAt ns "{name} depends on {ax}"
  if names.isEmpty then throwErrorAt ns "nothing under {pre}"
  logInfo m!"{names.length} declarations under {pre} use only core axioms"

#assert_core_axioms_under Formal
