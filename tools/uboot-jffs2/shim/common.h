/* Host shim for U-Boot 1.3.0-rc2's fs/jffs2 (tools/uboot-jffs2/check.sh): just enough of U-Boot's headers. */
#ifndef SHIM_COMMON_H
#define SHIM_COMMON_H
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>
#include <asm/types.h>
typedef unsigned long ulong;
typedef unsigned char uchar;
typedef unsigned short ushort;
typedef unsigned int uint;
#define CFG_MAX_FLASH_SECT 64
typedef struct {
	ulong size;
	ushort sector_count;
	ulong flash_id;
	ulong start[CFG_MAX_FLASH_SECT];
	uchar protect[CFG_MAX_FLASH_SECT];
} flash_info_t;
/* U-Boot's puts() doesn't append a newline. */
#undef puts
#define puts(s) fputs((s), stdout)
static inline int ctrlc(void) { return 0; }
/* lib_generic/crc32.c: CRC-32 without the pre- and post-inversion (what JFFS2 uses). */
unsigned long crc32_no_comp(unsigned long crc, const unsigned char *buf, unsigned int len);
#endif
