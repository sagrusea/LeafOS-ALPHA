/* Use TinyCC's cross-linker. LeafOS loads fixed-address LEAFAPP images. */
#include "tcc.h"
#include <sys/stat.h>
#undef TCC_IS_NATIVE
#undef CONFIG_TCC_BACKTRACE
#undef CONFIG_TCC_BCHECK

/* The ELF reader expects whole sections, but fd_read transfers at most 4 KiB. */
static ssize_t read_section(int fd, void *buf, size_t size) {
    size_t done = 0;
    while (done < size) {
        ssize_t n = read(fd, (char *)buf + done, size - done);
        if (n < 0) return -1;
        if (!n || fd == STDIN_FILENO) return done + n;
        done += n;
    }
    return done;
}

#define read read_section
#include "libtcc.c"
#undef read

#define APP_BASE 0x7f8000001000ULL
#define APP_LIMIT (512 * 1024)

static int segment(Section *sec) {
    if (!(sec->sh_flags & SHF_WRITE)) return 0;
    return sec->sh_type == SHT_NOBITS ? 2 : 1;
}

static int write_app(TCCState *s, const char *path) {
    size_t start[3], size[3], end = 0;
    resolve_common_syms(s);
    build_got_entries(s);
    /* Match the kernel's RX, page-aligned RW, and contiguous zero-fill layout. */
    for (int part = 0; part < 3; part++) {
        if (part == 1) end = (end + 4095) & ~4095UL;
        start[part] = end;
        for (int i = 1; i < s->nb_sections; i++) {
            Section *sec = s->sections[i];
            if (!(sec->sh_flags & SHF_ALLOC) || segment(sec) != part) continue;
            size_t align = sec->sh_addralign;
            if (align > 4096) tcc_error("unsupported section alignment");
            if (align) end = (end + align - 1) & -align;
            if (end > APP_LIMIT || sec->data_offset > APP_LIMIT - end)
                tcc_error("app exceeds 512 KiB");
            sec->sh_addr = APP_BASE + end;
            end += sec->data_offset;
        }
        size[part] = end - start[part];
    }
    relocate_syms(s, s->symtab, 1);
    if (s->nb_errors) return 1;
    for (int i = 1; i < s->nb_sections; i++) {
        Section *sec = s->sections[i];
        if (sec->reloc && (sec->sh_flags & SHF_ALLOC)) relocate_section(s, sec);
    }
    relocate_plt(s);
    fill_got(s);
    if (s->nb_errors) return 1;

    uint64_t entry = get_elf_sym_addr(s, "_start", 1) - APP_BASE;
    if (entry >= size[0]) tcc_error("invalid entry point");
    uint64_t header[] = {0, 1 | (48ULL << 16), entry, size[0], size[1], size[2]};
    memcpy(header, "LEAFAPP", 8);
    size_t length = sizeof header + size[0] + size[1];
    unsigned char *image = tcc_mallocz(length);
    memcpy(image, header, sizeof header);
    for (int i = 1; i < s->nb_sections; i++) {
        Section *sec = s->sections[i];
        if (!(sec->sh_flags & SHF_ALLOC) || !sec->data_offset || segment(sec) == 2) continue;
        size_t offset = sec->sh_addr - APP_BASE - start[segment(sec)];
        if (segment(sec)) offset += size[0];
        memcpy(image + sizeof header + offset, sec->data, sec->data_offset);
    }
    FILE *out = fopen(path, "wb");
    if (!out) tcc_error("cannot open '%s' for writing", path);
    int failed = fwrite(image, 1, length, out) != length;
    if (fclose(out) || failed) tcc_error("cannot write '%s'", path);
    mode_t mask = umask(0);
    umask(mask);
    if (chmod(path, 0777 & ~mask)) tcc_error("cannot mark '%s' executable", path);
    tcc_free(image);
    return 0;
}

int main(int argc, char **argv) {
    TCCState *s = tcc_new();
    int opt = tcc_parse_args(s, &argc, &argv, 1);
    if (s->verbose || opt == OPT_V) puts("TinyCC " TCC_VERSION " (x86_64 LeafOS)");
    if (opt == OPT_V) return 0;
    if (opt == OPT_HELP || opt == OPT_HELP2 || !s->nb_files) {
        puts("usage: tcc [-Ipath] [-Dname=value] [-c | -E] [-o output] file.c ...\n"
             "Default output is a.app. Use -c for ELF objects or -E to preprocess.");
        return 0;
    }
    if (opt || s->nb_libraries || (s->output_type && s->output_type != TCC_OUTPUT_OBJ &&
        s->output_type != TCC_OUTPUT_PREPROCESS && s->output_type != TCC_OUTPUT_EXE))
        tcc_error("unsupported LeafOS output mode or library");
    int mode = s->output_type ? s->output_type : TCC_OUTPUT_EXE;
    int runtime = !s->nostdlib;
    s->nostdlib = 1;
    s->static_link = 1;
    tcc_define_symbol(s, "__leafos__", "1");
    tcc_set_output_type(s, mode);
    s->ppfp = stdout;
    if (mode == TCC_OUTPUT_PREPROCESS && s->outfile) {
        s->ppfp = fopen(s->outfile, "w");
        if (!s->ppfp) tcc_error("cannot open '%s'", s->outfile);
    }
    for (int i = 0; i < s->nb_files; i++) {
        s->filetype = s->files[i]->type;
        if (tcc_add_file(s, s->files[i]->name) < 0) return 1;
    }
    s->filetype = 0;
    if (mode == TCC_OUTPUT_PREPROCESS)
        return ferror(s->ppfp) || (s->outfile && fclose(s->ppfp));
    if (mode == TCC_OUTPUT_OBJ) {
        char name[LEAFOS_MAX_SYSCALL_PATH + 3];
        pstrcpy(name, sizeof name, tcc_basename(s->files[0]->name));
        strcpy(tcc_fileextension(name), ".o");
        return tcc_output_file(s, s->outfile ? s->outfile : name) < 0;
    }
    if (runtime && tcc_add_file(s, "/usr/lib/tcc/leafos.o") < 0) return 1;
    return write_app(s, s->outfile ? s->outfile : "a.app");
}
