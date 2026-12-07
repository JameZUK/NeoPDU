/*
 * px-boot v3: boot selector for the Raritan Dominion PX (KIRA100, FA526 = ARMv4, no Thumb).
 * The design is in this comment.
 *
 * It sits at the front of /uImage. U-Boot 1.3 (`fsload uImage; bootm`) copies the uImage data to its load
 * address (0x00800000) and jumps here with r0 = 0, r1 = machine id, r2 = ATAG list, MMU and caches off.
 *
 *   uImage data 0x0000  this code and its parameter table
 *               0x1000  the complete stock uImage, byte-identical to the vendor's (the way back)
 *               0x1040  the stock zImage
 *
 * RAM (outside U-Boot's fsload buffer 0xf00000.., its bootm copy 0x800000.., its stack/heap 0x017b0000..):
 *   REQ   0x01100000  trial request + page list, written by the running stock system just before a restart
 *   DEST  0x01101000  where a trial payload (a zImage with appended DTB) is assembled, up to 0x01600000
 *   WIN   0x01600000  1 MB log window: 4 KB marker page (+ ATAG scratch), then the trial kernel's ramoops
 *
 * The trial payload is NOT in a contiguous block when the stock system restarts. (The stock 2.6.23 kernel can't
 * write memory hidden from it: its write-fault path oopses on pages in a hole between banks.) It is in
 * ordinary 4 KB pages the stock tool owned, each starting with a 16-byte tag: "PXPG", session, index, 0,
 * then 4080 payload bytes. The request lists their physical addresses in order; px-boot gathers them.
 *
 * Paths:
 *   1. No request, no live marker: jump to the stock zImage with r0/r1/r2 as U-Boot passed them. Nothing
 *      else is read or written beyond the magic checks.
 *   2. A request: consume it first (used at most once). Check every page (aligned; in RAM; not the request
 *      page or inside the destination; tag magic, session and index right), copy it to DEST, CRC the result. Any failure:
 *      write a marker saying why and take path 3, so the stock system can read the reason. Success: write a
 *      marker "trial started", arm the FTWDT010 watchdog exactly as the vendor driver does (32.768 kHz,
 *      system reset), which bounds the trial's lifetime in hardware, and start the trial zImage.
 *   3. A live marker with boots left to protect: count one down, rewrite U-Boot's ATAG memory banks so the
 *      stock kernel never uses the log window (the stock tool only ever READS it, which the stock kernel
 *      handles), arm the watchdog for 600 s as a safety net (the stock `watchdog` daemon takes it over at
 *      boot), jump to stock. Any doubt about the ATAG list: leave it untouched.
 *
 * Request (REQ): +0 "PXTG" +4 ~magic +8 length +12 CRC-32 (zlib) +16 watchdog s (0 = 600) +20 session
 *                +24 pages +28 0 +32 page addresses[pages]  (pages = ceil(length / 4080), at most 1016)
 * Marker (WIN):  +0 "PXLG" +4 ~magic +8 boots left to protect +12 event +16 length +20 expected CRC
 *                +24 computed CRC (event 5: the failing page index) +28 watchdog s +32 px-boot version
 *                +36 ATAG rewrite result (1 done, 0 left alone)
 * Events: 1 trial started, 2 rejected: length, 3 rejected: CRC, 4 rejected: page count, 5 rejected: page
 */
	.syntax unified
	.arch armv4
	.arm
	.text
	.global _start

#ifndef WDT_BASE
#define WDT_BASE	0x98500000	/* FTWDT010 */
#endif
#define REQ_ADDR	0x01100000
#define PAYLOAD_OFF	0x1000
#define PAYLOAD_MAX	0x004ff000	/* DEST ends at 0x01600000 at most */
#define WIN_BASE	0x01600000
#define WIN_SIZE	0x00100000
#define SCRATCH_OFF	0x800		/* ATAG rebuild buffer inside the marker page */
#define SCRATCH_MAX	0x700
#define STOCK_OFF	0x1040
#define VERSION		3
#define PAGE_DATA	4080		/* payload bytes per tagged page */
#define MAX_PAGES	1016		/* (4096 - 32) / 4 */
#define LIST_OFF	32

#define REQ_MAGIC	0x47545850	/* "PXTG" */
#define REQ_USED	0x44455355	/* "USED" */
#define PAGE_MAGIC	0x47505850	/* "PXPG" */
#define MRK_MAGIC	0x474c5850	/* "PXLG" */
#define EV_TRIAL	1
#define EV_BAD_LEN	2
#define EV_BAD_CRC	3
#define EV_BAD_COUNT	4
#define EV_BAD_PAGE	5
#define ATAG_CORE	0x54410001
#define ATAG_MEM	0x54410002
#define WD_DEFAULT	600
#define WD_MIN		60
#define WD_MAX		1800

_start:
	b	main

	/* Parameter table, offset 0x04 (read by tools/pxboot_build.py and the tests). */
	.word	0x54425850		/* +0x04 "PXBT" */
	.word	VERSION			/* +0x08 */
	.word	STOCK_OFF		/* +0x0c */
	.word	WDT_BASE		/* +0x10 */
	.word	REQ_ADDR		/* +0x14 */
	.word	PAYLOAD_OFF		/* +0x18 */
	.word	PAYLOAD_MAX		/* +0x1c */
	.word	WIN_BASE		/* +0x20 */
	.word	WIN_SIZE		/* +0x24 */

main:
	mov	r10, r1			/* U-Boot's machine id and ATAG pointer, kept for whichever kernel */
	mov	r11, r2

	/* ---- path 2: a trial request? ---- */
	ldr	r4, k_req
	ldr	r0, [r4, #0]
	ldr	r1, k_req_magic
	cmp	r0, r1
	bne	stock_path
	ldr	r0, [r4, #4]
	mvn	r0, r0
	cmp	r0, r1
	bne	stock_path

	ldr	r0, k_req_used		/* consume it: a later reset never sees it again */
	str	r0, [r4, #0]
	mov	r0, #0
	str	r0, [r4, #4]

	ldr	r5, [r4, #8]		/* length */
	cmp	r5, #0
	beq	bad_len
	ldr	r0, k_payload_max
	cmp	r5, r0
	bhi	bad_len

	/* pages must be ceil(length / 4080), 1..MAX_PAGES (no divide on ARMv4: count down) */
	ldr	r3, [r4, #24]		/* pages, as the request says */
	ldr	r1, k_max_pages
	cmp	r3, r1
	bhi	bad_count
	mov	r0, r5
	mov	r2, #0
	ldr	r1, k_page_data
count_loop:
	add	r2, r2, #1
	subs	r0, r0, r1
	bhi	count_loop
	cmp	r2, r3
	bne	bad_count

	/* I-cache on for the gather and CRC loops (invalidated first); D-cache stays off. */
	mov	r0, #0
	mcr	p15, 0, r0, c7, c5, 0
	mrc	p15, 0, r0, c1, c0, 0
	orr	r0, r0, #0x1000
	mcr	p15, 0, r0, c1, c0, 0

	/* Gather. r1 list pointer, r2 index, r3 pages, r5 length, r8 DEST, r9 session; r0 r6 r7 r12 lr temps. */
	ldr	r9, [r4, #20]
	add	r8, r4, #PAYLOAD_OFF
	add	r1, r4, #LIST_OFF
	mov	r2, #0
	mov	r12, r8			/* r12 = next destination byte */
gather_page:
	ldr	r0, [r1], #4		/* source page */
	tst	r0, #0xff0		/* 4 KB aligned (low 4 bits checked below) */
	bne	bad_page
	tst	r0, #0xf
	bne	bad_page
	cmp	r0, #0x02000000		/* RAM only (32 MB): never read device registers */
	bhs	bad_page
	cmp	r0, r4			/* not the request page itself */
	beq	bad_page
	cmp	r0, r8			/* not inside [DEST, DEST + length + 4 KB): it could be overwritten first */
	blo	gp_ok_range
	add	r6, r8, r5
	add	r6, r6, #0x1000
	cmp	r0, r6
	blo	bad_page
gp_ok_range:
	ldr	r6, [r0, #0]
	ldr	r7, k_page_magic
	cmp	r6, r7
	bne	bad_page
	ldr	r6, [r0, #4]
	cmp	r6, r9
	bne	bad_page
	ldr	r6, [r0, #8]
	cmp	r6, r2
	bne	bad_page
	add	r0, r0, #16		/* copy the 4080 data bytes (whole words; the destination has room) */
	ldr	lr, k_page_data
gp_copy:
	ldr	r6, [r0], #4
	str	r6, [r12], #4
	subs	lr, lr, #4
	bne	gp_copy
	add	r2, r2, #1
	cmp	r2, r3
	bne	gather_page

	/* CRC-32 (IEEE, reflected, as zlib) of the assembled payload */
	mov	r2, r8
	mov	r3, r5
	mvn	r0, #0
	ldr	r1, k_poly
crc_byte:
	ldrb	r9, [r2], #1
	eor	r0, r0, r9
	mov	r9, #8
crc_bit:
	movs	r0, r0, lsr #1
	eorcs	r0, r0, r1
	subs	r9, r9, #1
	bne	crc_bit
	subs	r3, r3, #1
	bne	crc_byte
	mvn	r9, r0			/* r9 = computed CRC */

	bl	icache_off

	ldr	r6, [r4, #12]		/* expected CRC */
	ldr	r7, [r4, #16]		/* watchdog seconds */
	cmp	r9, r6
	bne	bad_crc

	/* Watchdog seconds: 0 -> default, then clamp to [WD_MIN, WD_MAX]. */
	cmp	r7, #0
	ldreq	r7, k_wd_default
	cmp	r7, #WD_MIN
	movlo	r7, #WD_MIN
	ldr	r0, k_wd_max
	cmp	r7, r0
	movhi	r7, r0

	mov	r0, #EV_TRIAL
	mov	r1, #2			/* protect the logs on the next two stock boots */
	bl	write_marker
	mov	r0, r7
	bl	arm_wdt

	mov	r0, #0			/* start the trial zImage */
	mov	r1, r10
	mov	r2, r11
	mov	pc, r8

	/* rejections: record why, then boot stock with this boot's logs window protected */
bad_page:
	bl	icache_off
	mov	r9, r2			/* the failing page index */
	mov	r0, #EV_BAD_PAGE
	b	reject
bad_count:
	mov	r9, r3
	mov	r0, #EV_BAD_COUNT
	b	reject
bad_len:
	mov	r9, #0
	mov	r0, #EV_BAD_LEN
	b	reject
bad_crc:
	mov	r0, #EV_BAD_CRC
reject:
	ldr	r5, [r4, #8]		/* fields for the marker, re-read from the (consumed) request */
	ldr	r6, [r4, #12]
	ldr	r7, [r4, #16]
	mov	r1, #1			/* protect this stock boot, so the reason can be read */
	bl	write_marker
	/* fall through */

	/* ---- paths 1 and 3 ---- */
stock_path:
	ldr	r4, k_win
	ldr	r0, [r4, #0]
	ldr	r1, k_mrk_magic
	cmp	r0, r1
	bne	stock_jump
	ldr	r0, [r4, #4]
	mvn	r0, r0
	cmp	r0, r1
	bne	stock_jump
	ldr	r0, [r4, #8]		/* boots left to protect: 1 or 2, anything else is stale */
	sub	r1, r0, #1
	cmp	r1, #1
	bhi	stock_jump
	str	r1, [r4, #8]

	bl	split_atags		/* r0 = 1 if rewritten, 0 if left alone */
	str	r0, [r4, #36]
	ldr	r0, k_wd_default
	bl	arm_wdt

stock_jump:
	adr	r3, _start
	ldr	r0, k_stock_off
	add	r3, r3, r0
	mov	r0, #0
	mov	r1, r10
	mov	r2, r11
	mov	pc, r3

/* icache_off: whichever kernel starts next sees the caches as U-Boot left them. Clobbers r0. */
icache_off:
	mrc	p15, 0, r0, c1, c0, 0
	bic	r0, r0, #0x1000
	mcr	p15, 0, r0, c1, c0, 0
	mov	r0, #0
	mcr	p15, 0, r0, c7, c5, 0
	mov	pc, lr

/* write_marker(r0 = event, r1 = boots to protect); reads r5 length, r6 expected CRC, r9 computed CRC (or the
 * failing index), r7 watchdog s. Clobbers r2, r3. Leaf. */
write_marker:
	ldr	r2, k_win
	ldr	r3, k_mrk_magic
	str	r3, [r2, #0]
	mvn	r3, r3
	str	r3, [r2, #4]
	str	r1, [r2, #8]
	str	r0, [r2, #12]
	str	r5, [r2, #16]
	str	r6, [r2, #20]
	str	r9, [r2, #24]
	str	r7, [r2, #28]
	mov	r3, #VERSION
	str	r3, [r2, #32]
	mov	r3, #0
	str	r3, [r2, #36]
	mov	pc, lr

/* arm_wdt(r0 = seconds): FTWDT010 as the vendor's ftwdt101dog_open: CR = 0, LOAD = s << 15 (32.768 kHz),
 * RESTART = 0x5ab9, CR = 0x12 (external clock | system reset), CR = 0x13 (| enable). Clobbers r0, r2, r3. */
arm_wdt:
	ldr	r2, k_wdt
	mov	r3, r0, lsl #15
	mov	r0, #0
	strb	r0, [r2, #0x0c]		/* CR = 0: stopped */
	str	r3, [r2, #0x04]		/* LOAD */
	ldr	r0, k_restart
	str	r0, [r2, #0x08]
	mov	r0, #0x12
	strb	r0, [r2, #0x0c]
	mov	r0, #0x13
	strb	r0, [r2, #0x0c]
	mov	pc, lr

/* split_atags: rewrite the ATAG list at r11 so that no ATAG_MEM bank covers the log window
 * [WIN_BASE, WIN_BASE + WIN_SIZE). The new list is built in the scratch buffer and copied back only if the
 * whole old list parsed cleanly. Returns r0 = 1 if rewritten, 0 if left alone. Clobbers r0-r3, r5-r9, r12.
 * Leaf; r4, r10, r11 kept. */
split_atags:
	mov	r12, lr
	ldr	r9, k_win		/* r9 = protected start */
	ldr	r8, k_win_size
	add	r8, r9, r8		/* r8 = protected end */
	/* The list must be word-aligned in [0x100, 0x3000] (U-Boot puts it at 0x100). */
	tst	r11, #3
	bne	sa_leave
	cmp	r11, #0x100
	blo	sa_leave
	cmp	r11, #0x3000
	bhi	sa_leave
	ldr	r0, [r11, #4]
	ldr	r1, k_atag_core
	cmp	r0, r1
	bne	sa_leave
	mov	r2, r11			/* r2 = source tag */
	add	r3, r9, #SCRATCH_OFF	/* r3 = destination (scratch in the marker page) */
	add	r7, r3, #SCRATCH_MAX	/* r7 = destination limit */
	mov	r6, #32			/* at most 32 tags */
sa_tag:
	ldr	r0, [r2, #0]		/* size in words (0 = ATAG_NONE) */
	cmp	r0, #0
	beq	sa_end
	cmp	r0, #2
	blo	sa_leave
	cmp	r0, #64
	bhi	sa_leave
	subs	r6, r6, #1
	beq	sa_leave
	ldr	r1, [r2, #4]
	ldr	r5, k_atag_mem
	cmp	r1, r5
	bne	sa_copy
	cmp	r0, #4
	bne	sa_leave		/* a malformed memory tag: don't guess */
	ldr	r1, [r2, #8]		/* bank size */
	ldr	r5, [r2, #12]		/* bank start */
	add	r1, r1, r5		/* r1 = bank end */
	cmp	r5, r8			/* no overlap if start >= protected end ... */
	bhs	sa_copy
	cmp	r1, r9			/* ... or end <= protected start */
	bls	sa_copy
	cmp	r5, r9			/* part below: [start, protected start) */
	bhs	sa_above
	add	r0, r3, #16
	cmp	r0, r7
	bhi	sa_leave
	mov	r0, #4
	str	r0, [r3], #4
	ldr	r0, k_atag_mem
	str	r0, [r3], #4
	sub	r0, r9, r5
	str	r0, [r3], #4
	str	r5, [r3], #4
sa_above:
	cmp	r1, r8			/* part above: [protected end, end) */
	bls	sa_next_mem
	add	r0, r3, #16
	cmp	r0, r7
	bhi	sa_leave
	mov	r0, #4
	str	r0, [r3], #4
	ldr	r0, k_atag_mem
	str	r0, [r3], #4
	sub	r0, r1, r8
	str	r0, [r3], #4
	str	r8, [r3], #4
sa_next_mem:
	add	r2, r2, #16
	b	sa_tag
sa_copy:				/* copy r0 words unchanged */
	add	r1, r3, r0, lsl #2
	cmp	r1, r7
	bhi	sa_leave
sa_copy_word:
	ldr	r1, [r2], #4
	str	r1, [r3], #4
	subs	r0, r0, #1
	bne	sa_copy_word
	b	sa_tag
sa_end:
	add	r0, r3, #8
	cmp	r0, r7
	bhi	sa_leave
	mov	r0, #0			/* ATAG_NONE */
	str	r0, [r3], #4
	str	r0, [r3], #4
	/* copy the scratch list back over the original */
	add	r2, r9, #SCRATCH_OFF
	sub	r5, r3, r2		/* bytes */
	add	r0, r11, r5
	cmp	r0, #0x4000		/* must stay below the kernel's page tables */
	bhi	sa_leave
	mov	r1, r11
sa_back:
	ldr	r0, [r2], #4
	str	r0, [r1], #4
	subs	r5, r5, #4
	bne	sa_back
	mov	r0, #1
	mov	pc, r12
sa_leave:
	mov	r0, #0
	mov	pc, r12

k_req:		.word	REQ_ADDR
k_req_magic:	.word	REQ_MAGIC
k_req_used:	.word	REQ_USED
k_payload_max:	.word	PAYLOAD_MAX
k_max_pages:	.word	MAX_PAGES
k_page_data:	.word	PAGE_DATA
k_page_magic:	.word	PAGE_MAGIC
k_poly:		.word	0xedb88320
k_wd_default:	.word	WD_DEFAULT
k_wd_max:	.word	WD_MAX
k_win:		.word	WIN_BASE
k_win_size:	.word	WIN_SIZE
k_mrk_magic:	.word	MRK_MAGIC
k_stock_off:	.word	STOCK_OFF
k_wdt:		.word	WDT_BASE
k_restart:	.word	0x5ab9
k_atag_core:	.word	ATAG_CORE
k_atag_mem:	.word	ATAG_MEM
