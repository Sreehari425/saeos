namespace SaeosVerification

namespace FrameOwnership

/-- A live frame has one reference plus the recorded number of additional references. -/
inductive State where
  | free
  | reserved
  | held (id : Nat)
  | live (additional : Nat)
  deriving DecidableEq

inductive Operation where
  | allocate
  | reserve
  | hold (id : Nat)
  | releaseHold (id : Nat)
  | retain
  | release

def step (state : State) (operation : Operation) : Option State :=
  match state, operation with
  | .free, .allocate => some (.live 0)
  | .free, .reserve | .held _, .reserve => some .reserved
  | .free, .hold id => some (.held id)
  | .held heldId, .releaseHold id => if heldId = id then some .free else none
  | .live refs, .retain => some (.live (refs + 1))
  | .live 0, .release => some .free
  | .live (refs + 1), .release => some (.live refs)
  | _, _ => none

theorem live_frame_cannot_be_allocated (refs : Nat) :
    step (.live refs) .allocate = none := rfl

theorem last_reference_releases_frame (refs : Nat) :
    step (.live refs) .release = some .free ↔ refs = 0 := by
  cases refs <;> simp [step]

theorem reserve_ends_hold (id releaseId : Nat) :
    (step (.held id) .reserve).bind (step · (.releaseHold releaseId)) = none := rfl

theorem hold_can_only_be_released_by_its_owner (heldId id : Nat) :
    step (.held heldId) (.releaseHold id) = some .free ↔ heldId = id := by
  by_cases hOwner : heldId = id <;> simp [step, hOwner]

theorem retain_then_release_preserves_owner (refs : Nat) :
    (step (.live refs) .retain).bind (step · .release) = some (.live refs) := rfl

def frameBytes : Nat := 4096

def firstUsable (start : Nat) : Nat :=
  (max start frameBytes + frameBytes - 1) / frameBytes

def lastUsable (rangeEnd : Nat) : Nat := rangeEnd / frameBytes

/-- Frame initialization admits complete nonzero frames and clips to the tracking limit. -/
def bootUsable (start rangeEnd limit frame : Nat) : Prop :=
  firstUsable start ≤ frame ∧ frame < lastUsable rangeEnd ∧ frame < limit

theorem boot_usable_iff_page_contained (start rangeEnd limit frame : Nat) :
    bootUsable start rangeEnd limit frame ↔
      0 < frame ∧ start ≤ frame * frameBytes ∧
        (frame + 1) * frameBytes ≤ rangeEnd ∧ frame < limit := by
  unfold bootUsable firstUsable lastUsable frameBytes
  by_cases hStart : start ≤ 4096
  · rw [Nat.max_eq_right hStart]
    omega
  · rw [Nat.max_eq_left (by omega)]
    omega

def initialState (usable metadata : Nat → Bool) (frame : Nat) : State :=
  if usable frame && !metadata frame then .free else .reserved

theorem metadata_starts_reserved (usable metadata : Nat → Bool) (frame : Nat)
    (hMetadata : metadata frame = true) :
    initialState usable metadata frame = .reserved := by
  simp [initialState, hMetadata]

end FrameOwnership
end SaeosVerification
