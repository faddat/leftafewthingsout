/- outer /- nested comment -/ still outer -/
-- leading line comment
def betaLabel : String := "-- literal inside string"
theorem beta_r1 (n : Nat) : n + 0 = n := by
  simp -- inline comment
