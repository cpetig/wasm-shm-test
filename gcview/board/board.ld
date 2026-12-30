/* STM32F429ZI, the board of cpetig/wasm-embedded */
MEMORY
{
  FLASH (rx) : ORIGIN = 0x08000000, LENGTH = 2048K
  BLOCKS (rw) : ORIGIN = 0x20000000, LENGTH = 64K
  RAM (rw) : ORIGIN = 0x20010000, LENGTH = 128K
  CCM (rw) : ORIGIN = 0x10000000, LENGTH = 64K
}
ENTRY(reset)
SECTIONS
{
  .vectors : { KEEP(*(.vectors)) } > FLASH
  .text : { *(.text*) *(.rodata*) } > FLASH
  .blocks (NOLOAD) : { *(.synth.wasm_mem_1) } > BLOCKS
  .mem0 (NOLOAD) : { *(.mem0) } > CCM
  .bss (NOLOAD) : { bss_start = .; *(.bss*) *(COMMON) . = ALIGN(4); bss_end = .; } > RAM
  /* everything else is a mistake: there is no code to initialize it */
  .data : { *(.data*) } > RAM
  ASSERT(SIZEOF(.data) == 0, "initialized data isn't supported")
  /DISCARD/ : { *(.ARM.*) *(.comment) *(.note*) }
}
