namespace SaeosVerification
namespace AllocationGeometry

def contains (start count frame : Nat) : Prop :=
  start ≤ frame ∧ frame < start + count

theorem buddy_split_covers_exactly (start half frame : Nat) :
    contains start (half + half) frame ↔
      contains start half frame ∨ contains (start + half) half frame := by
  unfold contains
  omega

theorem buddy_halves_are_disjoint (start half frame : Nat) :
    ¬ (contains start half frame ∧ contains (start + half) half frame) := by
  unfold contains
  omega

def alignedStart (address alignment : Nat) : Nat :=
  address + (alignment - address % alignment) % alignment

theorem aligned_start_respects_alignment (address alignment : Nat)
    (hAlignment : 0 < alignment) :
    alignedStart address alignment % alignment = 0 := by
  have hBelow := Nat.mod_lt address hAlignment
  by_cases hOffset : address % alignment = 0
  · simp [alignedStart, hOffset]
  · have hGap : alignment - address % alignment < alignment := by omega
    have hGapMod := Nat.mod_eq_of_lt hGap
    have hSum : address % alignment + (alignment - address % alignment) = alignment := by
      omega
    unfold alignedStart
    rw [hGapMod, Nat.add_mod address (alignment - address % alignment) alignment,
      hGapMod, hSum, Nat.mod_self]

theorem dma_extent_fits_below_limit (start capacity length limit offset : Nat)
    (hCapacity : length ≤ capacity) (hLimit : start + capacity ≤ limit)
    (hOffset : offset < length) :
    start + offset < limit := by omega

theorem boundary_aligned_dma_stays_in_window (window boundary length offset : Nat)
    (hLength : length ≤ boundary) (hOffset : offset < length) :
    window * boundary ≤ window * boundary + offset ∧
      window * boundary + offset < (window + 1) * boundary := by
  rw [Nat.add_mul, Nat.one_mul]
  omega

theorem guard_and_stack_do_not_overlap (slotOffset stackSize guardSize : Nat)
    (hGuard : slotOffset % (guardSize + stackSize) < guardSize) :
    ¬ (guardSize ≤ slotOffset % (guardSize + stackSize)) := by
  omega

end AllocationGeometry
end SaeosVerification
