import SaeosVerification.Mapping
import SaeosVerification.Mapping.Properties
import SaeosVerification.Mapping.Planner
import SaeosVerification.Mapping.PlannerProperties
import SaeosVerification.FrameOwnership
import SaeosVerification.AddressSpace
import SaeosVerification.AllocationGeometry
import Lean

open Lean Elab Command in
run_cmd do
  let theorems := #[
    ``SaeosVerification.planRange_exactCoverage,
    ``SaeosVerification.FrameOwnership.boot_usable_iff_page_contained,
    ``SaeosVerification.FrameOwnership.metadata_starts_reserved,
    ``SaeosVerification.FrameOwnership.last_reference_releases_frame,
    ``SaeosVerification.FrameOwnership.reserve_ends_hold,
    ``SaeosVerification.FrameOwnership.retain_then_release_preserves_owner,
    ``SaeosVerification.AddressSpace.restriction_preserves_wx,
    ``SaeosVerification.AddressSpace.update_preserves_kernel_half,
    ``SaeosVerification.AddressSpace.failed_update_preserves_translations,
    ``SaeosVerification.AddressSpace.cow_release_keeps_source_live,
    ``SaeosVerification.AddressSpace.device_offset_survives_split,
    ``SaeosVerification.AllocationGeometry.buddy_split_covers_exactly,
    ``SaeosVerification.AllocationGeometry.buddy_halves_are_disjoint,
    ``SaeosVerification.AllocationGeometry.aligned_start_respects_alignment,
    ``SaeosVerification.AllocationGeometry.dma_extent_fits_below_limit,
    ``SaeosVerification.AllocationGeometry.boundary_aligned_dma_stays_in_window,
    ``SaeosVerification.AllocationGeometry.guard_and_stack_do_not_overlap,
    ``SaeosVerification.AddressSpace.user_range_contains_only_user_bytes
  ]
  let allowed := #[`propext, `Classical.choice, `Quot.sound]
  for theoremName in theorems do
    for axiomName in ← collectAxioms theoremName do
      unless allowed.contains axiomName do
        throwError "{theoremName} depends on untracked axiom {axiomName}"
