import Mathlib

/-- Sample offline fixture Lean proof (0 sorrys, standard axioms only). -/
theorem fixture_add_comm (a b : Nat) : a + b = b + a := by
  exact Nat.add_comm a b
