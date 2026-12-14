OUTPUT_FORMAT("elf64-x86-64", "elf64-x86-64", "elf64-x86-64")
OUTPUT_ARCH(i386:x86-64)

PHDRS
{
    text         PT_LOAD         FLAGS(5) FILEHDR PHDRS; /* PF_R | PF_X */
    dynamic      PT_DYNAMIC      FLAGS(4);               /* PF_R */
    eh_frame_hdr PT_GNU_EH_FRAME;
}

SECTIONS
{
    /* [vvar] is always mapped immediately below [vdso] (one 4 KiB page before). */
    PROVIDE_HIDDEN(__saeos_vvar_page = -4096);

    . = SIZEOF_HEADERS;

    .hash           : { *(.hash) }          :text
    .gnu.hash       : { *(.gnu.hash) }      :text
    .dynsym         : { *(.dynsym) }        :text
    .dynstr         : { *(.dynstr) }        :text
    .gnu.version    : { *(.gnu.version) }   :text
    .gnu.version_d  : { *(.gnu.version_d) } :text

    .dynamic        : { *(.dynamic) }       :text :dynamic

    .rodata         : { *(.rodata .rodata.*) } :text

    .eh_frame_hdr   : { *(.eh_frame_hdr) }  :text :eh_frame_hdr
    .eh_frame       : { KEEP(*(.eh_frame)) } :text

    .text           : ALIGN(16) { *(.text .text.*) } :text

    /DISCARD/ : {
        *(.comment)
        *(.note.GNU-stack)
        *(.note.gnu.build-id)
        *(.note.gnu.property)
    }
}
