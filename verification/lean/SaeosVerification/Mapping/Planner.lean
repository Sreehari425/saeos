import SaeosVerification.Mapping.Properties

namespace SaeosVerification

/-- The limit used by the four-level x86-64 mapping model. -/
def fourLevelLimit : Nat := 2 ^ 47

/-- Base of the kernel's direct physical-memory mapping. -/
def kernelVirtualBase : Nat := 0xffff800000000000

inductive MappingMode where
  | direct
  | identity
  deriving DecidableEq, Repr

/-- Convert a physical address according to a mapping mode, rejecting addresses
at or above the four-level limit. -/
def virtualAddress (mode : MappingMode) (physical : Nat) : Option Nat :=
  if physical < fourLevelLimit then
    some (match mode with
      | .direct => kernelVirtualBase + physical
      | .identity => physical)
  else
    none

structure MappingChunk where
  physicalStart : Nat
  virtualStart : Nat
  size : Nat
  pageSize : PageSize
  deriving DecidableEq, Repr

/-- Construct one chunk using the page-selection policy. The caller supplies a
physical cursor and the bytes remaining in the range. -/
def mappingChunk (mode : MappingMode) (kind : MemoryKind)
    (physical remaining : Nat) (gigabytePages : Bool) : Option MappingChunk := do
  let virtualStart ← virtualAddress mode physical
  let pageSize := choosePage kind physical remaining gigabytePages
  pure {
    physicalStart := physical
    virtualStart := virtualStart
    size := pageBytes pageSize
    pageSize := pageSize
  }

/-- A fuel-bounded range walk. Fuel is measured in bytes, so every valid page
selection can consume at least one unit; the valid page-aligned input domain
uses `end - start` as sufficient fuel. -/
def walkRange (fuel physical rangeEnd : Nat) (mode : MappingMode)
    (kind : MemoryKind) (gigabytePages : Bool) : List MappingChunk :=
  match fuel with
  | 0 => []
  | fuel' + 1 =>
      if physical < rangeEnd then
        match mappingChunk mode kind physical (rangeEnd - physical) gigabytePages with
        | none => []
        | some chunk =>
            chunk :: walkRange fuel' (physical + chunk.size) rangeEnd mode kind gigabytePages
      else
        []

def planRange (start rangeEnd : Nat) (mode : MappingMode)
    (kind : MemoryKind) (gigabytePages : Bool) : List MappingChunk :=
  walkRange (rangeEnd - start) start rangeEnd mode kind gigabytePages

/-- Every successfully constructed chunk starts at the supplied physical cursor. -/
theorem mappingChunk_starts_at
    (mode : MappingMode) (kind : MemoryKind) (physical remaining : Nat)
    (gigabytePages : Bool) (chunk : MappingChunk)
    (hChunk : mappingChunk mode kind physical remaining gigabytePages = some chunk) :
    chunk.physicalStart = physical := by
  cases hAddress : virtualAddress mode physical <;>
    simp [mappingChunk, hAddress] at hChunk ⊢
  cases hChunk
  rfl

/-- A list is an exact contiguous cover when its chunks start at the cursor,
advance it by a positive in-range size, and finish exactly at the endpoint. -/
def ExactCoverage (chunks : List MappingChunk) (start rangeEnd : Nat) : Prop :=
  match chunks with
  | [] => start = rangeEnd
  | chunk :: rest =>
      chunk.physicalStart = start ∧
      0 < chunk.size ∧
      start + chunk.size ≤ rangeEnd ∧
      ExactCoverage rest (start + chunk.size) rangeEnd

/-- The canonical address window and alignment of a planned leaf. -/
def ValidLeaf (mode : MappingMode) (kind : MemoryKind) (chunk : MappingChunk) : Prop :=
  chunk.size = pageBytes chunk.pageSize ∧
  chunk.physicalStart % chunk.size = 0 ∧
  chunk.virtualStart % chunk.size = 0 ∧
  (match mode with
    | .identity =>
        chunk.virtualStart = chunk.physicalStart ∧
          chunk.virtualStart + chunk.size ≤ fourLevelLimit
    | .direct =>
        chunk.virtualStart = kernelVirtualBase + chunk.physicalStart ∧
          chunk.virtualStart + chunk.size ≤ 2 ^ 64) ∧
  (kind = .mmio → chunk.pageSize = .base)

private theorem choosePage_fits
    (kind : MemoryKind) (cursor remaining : Nat) (gigabytePages : Bool)
    (hCursor : cursor % 4096 = 0) (hRemaining : 4096 ≤ remaining) :
    let size := pageBytes (choosePage kind cursor remaining gigabytePages)
    0 < size ∧ size ≤ remaining ∧ cursor % size = 0 ∧ size % 4096 = 0 ∧
      (kernelVirtualBase + cursor) % size = 0 := by
  unfold choosePage
  dsimp only
  split
  · simp [pageBytes, kernelVirtualBase]
    <;> omega
  · split
    · rename_i hHuge
      obtain ⟨_, hAlign, hEnough⟩ := hHuge
      simp [pageBytes, kernelVirtualBase] at hAlign hEnough ⊢
      <;> omega
    · split
      · rename_i hLarge
        obtain ⟨hAlign, hEnough⟩ := hLarge
        simp [pageBytes, kernelVirtualBase] at hAlign hEnough ⊢
        <;> omega
      · simp [pageBytes, kernelVirtualBase]
        <;> omega

private theorem mappingChunk_aligned_step
    (mode : MappingMode) (kind : MemoryKind) (cursor rangeEnd : Nat)
    (gigabytePages : Bool)
    (hCursor : cursor % 4096 = 0) (hEnd : rangeEnd % 4096 = 0)
    (hLess : cursor < rangeEnd) (hLimit : rangeEnd ≤ fourLevelLimit) :
    ∃ chunk, mappingChunk mode kind cursor (rangeEnd - cursor) gigabytePages = some chunk ∧
      0 < chunk.size ∧ cursor + chunk.size ≤ rangeEnd ∧
      (cursor + chunk.size) % 4096 = 0 ∧ ValidLeaf mode kind chunk := by
  have hRemaining : 4096 ≤ rangeEnd - cursor := by omega
  have hCanonical : cursor < fourLevelLimit := by omega
  let page := choosePage kind cursor (rangeEnd - cursor) gigabytePages
  have hPage := choosePage_fits kind cursor (rangeEnd - cursor) gigabytePages hCursor hRemaining
  change 0 < pageBytes page ∧ pageBytes page ≤ rangeEnd - cursor ∧
    cursor % pageBytes page = 0 ∧ pageBytes page % 4096 = 0 ∧
    (kernelVirtualBase + cursor) % pageBytes page = 0 at hPage
  obtain ⟨hSize, hFits, hAligned, hMultiple, hDirectAligned⟩ := hPage
  have hNext : (cursor + pageBytes page) % 4096 = 0 := by
    simp [Nat.add_mod, hCursor, hMultiple]
  have hInside : cursor + pageBytes page ≤ rangeEnd := by omega
  have hMmio : kind = .mmio → page = .base := by
    intro hKind
    simp [page, hKind, mmio_uses_base_pages]
  cases mode with
  | identity =>
    refine ⟨⟨cursor, cursor, pageBytes page, page⟩, ?_, hSize, hInside, hNext, ?_⟩
    · simp [mappingChunk, virtualAddress, hCanonical, page]
    · exact ⟨rfl, hAligned, hAligned, ⟨rfl, Nat.le_trans hInside hLimit⟩, hMmio⟩
  | direct =>
    refine ⟨⟨cursor, kernelVirtualBase + cursor, pageBytes page, page⟩,
      ?_, hSize, hInside, hNext, ?_⟩
    · simp [mappingChunk, virtualAddress, hCanonical, page]
    · refine ⟨rfl, hAligned, hDirectAligned, ⟨rfl, ?_⟩, hMmio⟩
      change kernelVirtualBase + cursor + pageBytes page ≤ 2 ^ 64
      simp only [kernelVirtualBase, fourLevelLimit] at hLimit ⊢
      omega

theorem walkRange_exactCoverage
    (fuel start rangeEnd : Nat) (mode : MappingMode)
    (kind : MemoryKind) (gigabytePages : Bool)
    (hFuel : rangeEnd - start ≤ fuel)
    (hBounds : start ≤ rangeEnd)
    (hStart : start % 4096 = 0) (hEnd : rangeEnd % 4096 = 0)
    (hLimit : rangeEnd ≤ fourLevelLimit) :
    let chunks := walkRange fuel start rangeEnd mode kind gigabytePages
    ExactCoverage chunks start rangeEnd ∧ ∀ chunk ∈ chunks, ValidLeaf mode kind chunk := by
  induction fuel generalizing start with
  | zero =>
      have hEqual : start = rangeEnd := by omega
      simp [walkRange, ExactCoverage, hEqual]
  | succ fuel ih =>
      by_cases hLess : start < rangeEnd
      · obtain ⟨chunk, hChunk, hPositive, hFits, hAligned, hValid⟩ :=
          mappingChunk_aligned_step mode kind start rangeEnd gigabytePages hStart hEnd hLess hLimit
        obtain ⟨hCoverage, hLeaves⟩ :=
          ih (start + chunk.size) (by omega) hFits hAligned
        simp only [walkRange, hLess, ↓reduceIte, hChunk, ExactCoverage]
        refine ⟨⟨mappingChunk_starts_at mode kind start (rangeEnd - start) gigabytePages chunk
          hChunk, hPositive, hFits, hCoverage⟩, ?_⟩
        intro leaf hLeaf
        rcases List.mem_cons.mp hLeaf with hHead | hTail
        · simpa [hHead] using hValid
        · exact hLeaves leaf hTail
      · have hEqual : start = rangeEnd := by omega
        simp [walkRange, ExactCoverage, hEqual]

theorem planRange_exactCoverage
    (start rangeEnd : Nat) (mode : MappingMode)
    (kind : MemoryKind) (gigabytePages : Bool)
    (hBounds : start ≤ rangeEnd)
    (hStart : start % 4096 = 0) (hEnd : rangeEnd % 4096 = 0)
    (hLimit : rangeEnd ≤ fourLevelLimit) :
    let chunks := planRange start rangeEnd mode kind gigabytePages
    ExactCoverage chunks start rangeEnd ∧ ∀ chunk ∈ chunks, ValidLeaf mode kind chunk :=
  walkRange_exactCoverage (rangeEnd - start) start rangeEnd mode kind gigabytePages
    (Nat.le_refl _) hBounds hStart hEnd hLimit

end SaeosVerification
