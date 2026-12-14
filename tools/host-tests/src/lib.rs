#![feature(allocator_api)]
#![allow(dead_code)]

extern crate alloc;

#[cfg(test)]
mod alloc_counter;

// Keep the host-tested model identical to the kernel's pure buddy/bitmap
// model until the production allocator stress suite is moved into a library
// target of its own.
#[path = "../../../kernel/src/mm/allocator_model.rs"]
mod model;
pub use model::*;
#[path = "../../../userspace/coreutils/src/bav.rs"]
pub mod bav;
#[cfg(test)]
mod bav_tests;
#[path = "../../../kernel/src/boot/boot_info.rs"]
pub mod boot_info;

#[cfg(test)]
mod boot {
    pub use crate::boot_info;
}
#[path = "../../../kernel/src/mm/buddy.rs"]
pub mod buddy;
#[cfg(test)]
mod buddy_tests;
#[cfg(test)]
#[path = "../../../kernel/src/time/calendar.rs"]
mod calendar;
#[path = "../../../kernel/src/cmdline.rs"]
pub mod cmdline;
#[cfg(test)]
mod cmdline_tests;
#[path = "../../../kernel/src/mm/dma.rs"]
pub mod dma;
#[cfg(test)]
mod dma_tests;
#[path = "../../../kernel/src/exec/elf.rs"]
pub mod elf;
#[path = "../../../kernel/src/exec/stack.rs"]
pub mod exec_stack;
#[cfg(test)]
mod exec_tests;
#[cfg(test)]
mod fake_user;
#[path = "../../../kernel/src/fs/mod.rs"]
pub mod fs;
#[cfg(test)]
mod fs_model;
#[cfg(test)]
mod fs_tests;
#[path = "../../../kernel/src/drivers/hda/codec.rs"]
pub mod hda_codec;
#[cfg(test)]
mod hda_tests;
mod heap_model;
#[path = "../../../kernel/src/mm/holds.rs"]
pub mod holds;
#[cfg(test)]
mod holds_tests;
#[path = "../../../kernel/src/arch/x86_64/iommu/mod.rs"]
pub mod iommu;
#[cfg(test)]
mod iommu_tests;
#[path = "../../../kernel/src/klog_ring.rs"]
pub mod klog_ring;
#[cfg(test)]
mod libsaeos_tests;
#[cfg(test)]
mod line_edit_tests;
#[cfg(test)]
#[path = "../../../kernel/src/mm/mapping_model.rs"]
mod mapping_model;
#[cfg(test)]
mod msi_tests;
#[cfg(test)]
#[path = "../../../kernel/src/mm/page_update.rs"]
mod page_update;
#[cfg(test)]
#[path = "../../../userspace/libsaeos/src/password.rs"]
mod password;
#[path = "../../../kernel/src/drivers/pci/mod.rs"]
pub mod pci;
#[cfg(test)]
mod pci_tests;
#[path = "../../../kernel/src/mm/refcount.rs"]
pub mod refcount;
#[cfg(test)]
mod resample_tests;
#[path = "../../../userspace/sh/src/line_edit.rs"]
pub mod sh_line_edit;
#[path = "../../../userspace/sh/src/parse.rs"]
pub mod sh_parse;
#[cfg(test)]
mod sh_tests;
#[path = "../../../kernel/src/sound/mod.rs"]
pub mod sound;
#[cfg(test)]
mod sound_tests;
#[cfg(test)]
#[path = "../../../userspace/sshd/src/crypto.rs"]
mod ssh_crypto;
#[cfg(test)]
mod ssh_exchange_tests;
#[cfg(test)]
#[path = "../../../userspace/sshd/src/privilege.rs"]
mod ssh_privilege;
#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../userspace/sshd/src/wire.rs"]
mod ssh_wire;
#[path = "../../../kernel/src/syscall/mod.rs"]
pub mod syscall;
#[cfg(test)]
mod syscall_tests;
#[cfg(test)]
mod time_tests;
#[path = "../../../kernel/src/drivers/tty.rs"]
pub mod tty;
#[cfg(test)]
mod tty_tests;
#[path = "../../../kernel/src/mm/uaccess.rs"]
pub mod uaccess;
#[cfg(test)]
mod uaccess_tests;
#[path = "../../../userspace/libsaeos/src/heap.rs"]
pub mod user_heap;
#[path = "../../../userspace/libsaeos/src/lines.rs"]
pub mod user_lines;
#[path = "../../../userspace/libsaeos/src/startinfo.rs"]
pub mod user_startinfo;
#[path = "../../../userspace/libsaeos/src/tls_layout.rs"]
pub mod user_tls_layout;
#[cfg(test)]
mod vfio_tests;
#[path = "../../../kernel/src/mm/vma.rs"]
pub mod vma;
#[cfg(test)]
mod vma_tests;
#[path = "../../../kernel/src/mm/vmap.rs"]
pub mod vmap;
#[path = "../../../userspace/coreutils/src/wav.rs"]
pub mod wav;
#[cfg(test)]
mod wav_tests;
pub use heap_model::*;
mod lock_model;
#[path = "../../../kernel/src/task/mod.rs"]
mod task;
pub use task::*;
#[path = "../../../kernel/src/scheduler/futex.rs"]
pub mod futex;
#[cfg(test)]
mod futex_tests;
#[path = "../../../kernel/src/process.rs"]
mod process;
pub use process::*;

#[path = "../../../userspace/libsaeos/src/net/dns.rs"]
mod dns_wire;
#[path = "../../../kernel/src/net/mod.rs"]
mod net;
#[cfg(test)]
mod net_tests;
#[path = "../../../userspace/libsaeos/src/net/probe.rs"]
mod ping_probe;

#[cfg(test)]
#[path = "../../../userspace/coreutils/src/http.rs"]
mod http;
#[cfg(test)]
mod http_tests;

#[path = "../../../kernel/src/random/mod.rs"]
mod random;
#[cfg(test)]
#[path = "../../../kernel/src/drivers/virtio_blk.rs"]
mod virtio_blk;
#[cfg(test)]
#[path = "../../../kernel/src/drivers/virtio_pci.rs"]
mod virtio_pci;
#[cfg(test)]
#[path = "../../../kernel/src/drivers/virtio_rng.rs"]
mod virtio_rng;

#[cfg(test)]
#[test]
fn ssh_user_signature_cannot_replay_across_sessions() {
    let signing = ssh_crypto::SigningKey::new(&[21; 32]);
    let key = ssh_wire::key_blob(&signing.public);
    let original = ssh_wire::signed_user_request(&[42; 32], b"sae", &key);
    let signed = signing.sign(&original);
    assert!(ssh_crypto::verify(&signing.public, &original, &signed));
    for request in [
        ssh_wire::signed_user_request(&[88; 32], b"sae", &key),
        ssh_wire::signed_user_request(&[42; 32], b"other", &key),
    ] {
        assert!(!ssh_crypto::verify(&signing.public, &request, &signed));
    }
}

#[cfg(test)]
mod block_tests;
#[cfg(test)]
mod c_abi_tests;
#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod ext2_tests;
#[cfg(test)]
#[path = "../../../kernel/src/drivers/keymap.rs"]
mod keymap;
#[cfg(test)]
mod keymap_tests;
#[cfg(test)]
mod mouse_tests;
#[cfg(test)]
mod usb_keyboard_tests;
#[cfg(test)]
#[path = "../../../userspace/libsaeos/src/c_types.rs"]
mod user_c_types;
#[cfg(test)]
#[path = "../../../userspace/libsaeos/src/fstab.rs"]
mod user_fstab;
#[cfg(test)]
#[path = "../../../kernel/src/drivers/vt.rs"]
mod vt;
#[cfg(test)]
mod vt_tests;

#[cfg(feature = "crypto-user-api")]
#[path = "../../../kernel/src/crypto/mod.rs"]
pub mod crypto;
#[cfg(feature = "sysctl")]
#[path = "../../../kernel/src/sysctl.rs"]
pub mod sysctl;

#[cfg(all(test, feature = "crypto-user-api"))]
mod crypto_tests;
#[cfg(test)]
#[path = "../../../userspace/libsaeos/src/sysctl_parse.rs"]
mod sysctl_parse;

#[cfg(all(test, feature = "crypto-user-api"))]
mod aead_tests;
