/* Run U-Boot 1.3.0-rc2's own JFFS2 reader (fs/jffs2/jffs2_1pass.c, unmodified, with its mini_inflate) on the
 * host against a root-partition image: what `fsload uImage` would load on the Dominion PX.
 *   uboot-jffs2 IMAGE FILE OUT     list the root, load FILE, write it to OUT
 * The flash is mapped below 4 GB (MAP_32BIT): U-Boot keeps flash addresses in 32-bit integers. */
#define _GNU_SOURCE
#include <common.h>
#include <jffs2/jffs2.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

u32 jffs2_1pass_ls(struct part_info *part, const char *fname);
u32 jffs2_1pass_load(char *dest, struct part_info *part, const char *fname);
u32 jffs2_1pass_info(struct part_info *part);

flash_info_t flash_info[1];

int main(int argc, char **argv)
{
	if (argc != 4) {
		fprintf(stderr, "usage: %s IMAGE FILE OUT\n", argv[0]);
		return 2;
	}
	int fd = open(argv[1], O_RDONLY);
	struct stat st;
	if (fd < 0 || fstat(fd, &st) < 0) {
		perror(argv[1]);
		return 2;
	}
	void *base = mmap(NULL, st.st_size, PROT_READ, MAP_PRIVATE | MAP_32BIT, fd, 0);
	if (base == MAP_FAILED || (uintptr_t)base + st.st_size > 0xffffffffu) {
		perror("mmap below 4 GB");
		return 2;
	}
	flash_info[0].start[0] = (ulong)(uintptr_t)base;
	flash_info[0].size = st.st_size;
	static struct mtdids id = { .type = MTD_DEV_TYPE_NOR, .num = 0 };
	static struct mtd_device dev = { .id = &id };
	static struct part_info part = { .name = "root" };
	id.size = st.st_size;
	part.size = st.st_size;
	part.offset = 0;
	part.dev = &dev;

	printf("--- ls /\n");
	if (!jffs2_1pass_ls(&part, "/"))
		printf("ls failed\n");
	char *dest = calloc(1, 16 << 20);
	printf("--- load %s\n", argv[2]);
	u32 n = jffs2_1pass_load(dest, &part, argv[2]);
	printf("\nloaded %u bytes\n", n);
	if (!n)
		return 1;
	FILE *f = fopen(argv[3], "wb");
	if (!f || fwrite(dest, 1, n, f) != n || fclose(f)) {
		perror(argv[3]);
		return 2;
	}
	return 0;
}

/* U-Boot's lib_generic/crc32.c crc32_no_comp(), from zlib's crc32 (which inverts before and after). */
#include <zlib.h>
unsigned long crc32_no_comp(unsigned long c, const unsigned char *buf, unsigned int len)
{
	return ~crc32(~c & 0xffffffffUL, buf, len) & 0xffffffffUL;
}
