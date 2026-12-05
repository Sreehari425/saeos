import SaeosVerification.FrameOwnership
import SaeosVerification.Mapping.Planner

namespace SaeosVerification
namespace AddressSpace

structure Permission where
  user : Bool
  write : Bool
  execute : Bool

def Permission.restrict (parent child : Permission) : Permission :=
  ⟨parent.user && child.user, parent.write && child.write, parent.execute && child.execute⟩

def Permission.writeXorExecute (permission : Permission) : Prop :=
  ¬ (permission.write = true ∧ permission.execute = true)

theorem restriction_preserves_wx (parent child : Permission)
    (hWx : child.writeXorExecute) :
    (parent.restrict child).writeXorExecute := by
  intro ⟨hWrite, hExecute⟩
  simp [Permission.restrict] at hWrite hExecute
  exact hWx ⟨hWrite.2, hExecute.2⟩

structure Translation where
  frame : Nat
  permission : Permission

abbrev PageMap := Nat → Option Translation

/-- Model the lower-half update permitted on a single process root. -/
def updateUser (before : PageMap) (address : Nat) (entry : Option Translation) : PageMap :=
  fun query => if query = address ∧ address < fourLevelLimit then entry else before query

theorem update_preserves_kernel_half (before : PageMap) (address query : Nat)
    (entry : Option Translation) (hKernel : fourLevelLimit ≤ query) :
    updateUser before address entry query = before query := by
  have hOther : ¬ (query = address ∧ address < fourLevelLimit) := by omega
  simp [updateUser, hOther]

def updateUserBatch (before : PageMap) (check : Nat → Bool)
    (updates : List (Nat × Option Translation)) : PageMap :=
  if updates.all (fun update => check update.1) then
    updates.foldl (fun current update => updateUser current update.1 update.2) before
  else before

theorem failed_update_preserves_translations (before : PageMap) (check : Nat → Bool)
    (updates : List (Nat × Option Translation))
    (hFailed : updates.all (fun update => check update.1) = false) :
    updateUserBatch before check updates = before := by
  simp [updateUserBatch, hFailed]

/-- A shared COW source has at least two references before the writer copies it. -/
theorem cow_release_keeps_source_live (additional : Nat) :
    FrameOwnership.step (.live (additional + 1)) .release = some (.live additional) := rfl

def deviceAddress (physical regionStart address : Nat) : Nat :=
  physical + (address - regionStart)

theorem device_offset_survives_split (physical regionStart splitStart address : Nat)
    (hStart : regionStart ≤ splitStart) (hAddress : splitStart ≤ address) :
    deviceAddress (deviceAddress physical regionStart splitStart) splitStart address =
      deviceAddress physical regionStart address := by
  unfold deviceAddress
  omega

/-- Successful Rust range validation requires the sum to fit in u64 and below USER_TOP. -/
def userTop : Nat := 0x00007ffffffff000

def validUserRange (address length : Nat) : Prop :=
  address + length < 2 ^ 64 ∧ address + length ≤ userTop

theorem user_range_contains_only_user_bytes (address length offset : Nat)
    (hRange : validUserRange address length) (hOffset : offset < length) :
    address + offset < userTop := by
  unfold validUserRange at hRange
  omega

end AddressSpace
end SaeosVerification
