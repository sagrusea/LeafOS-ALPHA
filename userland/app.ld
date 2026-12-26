ENTRY(_start)

SECTIONS
{
    . = 0x7f8000001000;
    .text : ALIGN(16)
    {
        *(.text .text.* .ltext .ltext.*)
        *(.rodata .rodata.* .lrodata .lrodata.*)
    }
    . = ALIGN(4096);
    .data :
    {
        *(.data .data.* .ldata .ldata.* .got .got.*)
        . = ALIGN(16);
    }
    .bss :
    {
        *(.bss .bss.* .lbss .lbss.* COMMON)
    }
}
