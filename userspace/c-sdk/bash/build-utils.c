/* The file and text operations used by the Bash release build. */
#include <config.h>
#include <errno.h>
#include <regex.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int compare(const char *a, const char *b)
{
    FILE *left = fopen(a, "rb");
    FILE *right = fopen(b, "rb");
    if (!left || !right)
        return 2;
    int result = 0;
    for (;;) {
        int x = fgetc(left), y = fgetc(right);
        if (x != y) {
            result = 1;
            break;
        }
        if (x == EOF)
            break;
    }
    if (ferror(left) || ferror(right))
        result = 2;
    fclose(left);
    fclose(right);
    return result;
}

static int copy(const char *source, const char *dest)
{
    FILE *input = fopen(source, "rb");
    if (!input)
        return 1;
    struct stat info;
    if (fstat(fileno(input), &info))
        return 1;
    struct stat existing;
    if (!stat(dest, &existing) && info.st_ino == existing.st_ino && info.st_dev == existing.st_dev)
        return 1;
    FILE *output = fopen(dest, "wb");
    if (!output)
        return 1;
    char buffer[4096];
    size_t size;
    while ((size = fread(buffer, 1, sizeof buffer, input)))
        if (fwrite(buffer, 1, size, output) != size)
            return 1;
    int result = ferror(input) || fchmod(fileno(output), info.st_mode & 0777);
    fclose(input);
    return fclose(output) || result;
}

static int execute_mode(int argc, char **argv)
{
    if (argc < 3 || (strcmp(argv[1], "+x") && strcmp(argv[1], "u+x")))
        return 2;
    mode_t bits = argv[1][0] == 'u' ? 0100 : 0111;
    for (int i = 2; i < argc; ++i) {
        struct stat info;
        if (stat(argv[i], &info) || chmod(argv[i], (info.st_mode & 0777) | bits))
            return 1;
    }
    return 0;
}

static int expression(char **argv)
{
    if (!strcmp(argv[2], ":")) {
        regex_t pattern;
        regmatch_t match[2];
        if (regcomp(&pattern, argv[3], 0))
            return 2;
        int captures = pattern.re_nsub != 0;
        int ok = !regexec(&pattern, argv[1], 2, match, 0) && match[0].rm_so == 0;
        regfree(&pattern);
        if (!captures) {
            int count = ok ? match[0].rm_eo : 0;
            printf("%d\n", count);
            return count == 0;
        }
        if (!ok || match[1].rm_so < 0) {
            puts("");
            return 1;
        }
        int count = match[1].rm_eo - match[1].rm_so;
        printf("%.*s\n", count, argv[1] + match[1].rm_so);
        return count == 0;
    }

    char *end1, *end2;
    long left = strtol(argv[1], &end1, 10);
    long right = strtol(argv[3], &end2, 10);
    if (!strcmp(argv[2], "=")) {
        int equal = (*end1 || *end2) ? !strcmp(argv[1], argv[3]) : left == right;
        printf("%d\n", equal);
        return !equal;
    }
    long result;
    if (end1 == argv[1] || end2 == argv[3] || *end1 || *end2 ||
        strcmp(argv[2], "+") || __builtin_add_overflow(left, right, &result))
        return 2;
    printf("%ld\n", result);
    return result == 0;
}

static int single_byte(const char *operand)
{
    if (!operand[0])
        return EOF;
    if (!operand[1])
        return (unsigned char) operand[0];
    if (operand[0] != '\\')
        return EOF;
    char *end;
    unsigned long value = strtoul(operand + 1, &end, 8);
    return end != operand + 1 && !*end && value <= 255 ? (int) value : EOF;
}

static int translate(char **argv)
{
    int deleting = !strcmp(argv[1], "-d");
    int from = single_byte(argv[deleting ? 2 : 1]);
    int to = deleting ? 0 : single_byte(argv[2]);
    if (from == EOF || to == EOF)
        return 2;
    int byte;
    while ((byte = getchar()) != EOF) {
        if (deleting && byte == from)
            continue;
        if (putchar(byte == from ? to : byte) == EOF)
            return 1;
    }
    return ferror(stdin) != 0;
}

static int dump_bytes(int argc, char **argv)
{
    if (argc == 3 && !strcmp(argv[1], "-A") && !strcmp(argv[2], "x")) {
        size_t offset = 0;
        int byte;
        while ((byte = getchar()) != EOF) {
            if (!(offset % 16))
                printf("%06zx ", offset);
            printf("%02x%s", byte, offset % 16 == 15 ? "\n" : " ");
            ++offset;
        }
        if (offset % 16)
            puts("");
        printf("%06zx\n", offset);
        return ferror(stdin) != 0;
    }
    if (argc != 9 || strcmp(argv[1], "-A") || strcmp(argv[2], "n") ||
        strcmp(argv[3], "-t") || strcmp(argv[4], "d1") ||
        strcmp(argv[5], "-j") || strcmp(argv[7], "-N"))
        return 2;
    char *skip_end, *count_end;
    unsigned long skip = strtoul(argv[6], &skip_end, 10);
    unsigned long count = strtoul(argv[8], &count_end, 10);
    if (skip_end == argv[6] || count_end == argv[8] || *skip_end || *count_end)
        return 2;
    while (skip--)
        if (getchar() == EOF)
            return 1;
    int byte;
    while (count-- && (byte = getchar()) != EOF)
        printf(" %d", (signed char) byte);
    puts("");
    return ferror(stdin) != 0;
}

static int compare_lines(const void *left, const void *right)
{
    return strcmp(*(char *const *) left, *(char *const *) right);
}

static int sort_lines(void)
{
    char **lines = NULL;
    size_t count = 0, slots = 0;
    for (;;) {
        char *line = NULL;
        size_t capacity = 0;
        ssize_t length = getdelim(&line, &capacity, '\n', stdin);
        if (length < 0) {
            free(line);
            if (ferror(stdin))
                return 1;
            break;
        }
        if (count == slots) {
            slots = slots ? slots * 2 : 32;
            char **larger = realloc(lines, slots * sizeof(*lines));
            if (!larger)
                return 1;
            lines = larger;
        }
        lines[count++] = line;
        if (length > 0 && line[length - 1] == '\n')
            line[length - 1] = '\0';
    }
    if (count)
        qsort(lines, count, sizeof(*lines), compare_lines);
    for (size_t i = 0; i < count; ++i) {
        if (puts(lines[i]) == EOF)
            return 1;
        free(lines[i]);
    }
    free(lines);
    return fflush(stdout) == EOF;
}

int main(int argc, char **argv)
{
    const char *command = strrchr(argv[0], '/');
    command = command ? command + 1 : argv[0];
    if (!strcmp(command, "cmp")) {
        int quiet = argc > 1 && !strcmp(argv[1], "-s");
        if (argc != 3 + quiet)
            return 2;
        int status = compare(argv[1 + quiet], argv[2 + quiet]);
        if (status == 1 && !quiet)
            printf("%s %s differ\n", argv[1], argv[2]);
        return status;
    }
    if (!strcmp(command, "cp")) {
        int preserve = argc > 1 && !strcmp(argv[1], "-p");
        if (argc != 3 + preserve)
            return 2;
        if (copy(argv[1 + preserve], argv[2 + preserve])) {
            perror("cp");
            return 1;
        }
        return 0;
    }
    if (!strcmp(command, "chmod"))
        return execute_mode(argc, argv);
    if (!strcmp(command, "expr") && argc == 4)
        return expression(argv);
    if (!strcmp(command, "tr") && argc == 3)
        return translate(argv);
    if (!strcmp(command, "od"))
        return dump_bytes(argc, argv);
    if (!strcmp(command, "sort") && argc == 1)
        return sort_lines();
    if (!strcmp(command, "test") && argc == 3 && !strcmp(argv[1], "-r"))
        return access(argv[2], R_OK) != 0;
    if (!strcmp(command, "rmdir") && argc == 2)
        return rmdir(argv[1]) != 0;
    fprintf(stderr, "%s: unsupported arguments\n", command);
    return 2;
}
