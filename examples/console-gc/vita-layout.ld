/* vita-elf-create appends SCE import metadata to the executable
   segment. Leave a page before the writable segment even if .text
   happens to end just below the next page boundary. */
SECTIONS
{
    . = ALIGN(0x1000) + 0x1000;
}
INSERT BEFORE .init_array;
