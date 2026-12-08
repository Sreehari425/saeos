#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>

int main(void)
{
    unsigned char source[17891];
    unsigned char block[721];
    unsigned char check[sizeof source];
    for (size_t i = 0; i < sizeof source; ++i)
        source[i] = (unsigned char)(i * 91 + (i >> 3));

    if (mkdir("/data", 0755))
        return 1;
    FILE *input = fopen("/data/source", "w+b");
    if (!input || fwrite(source, 1, sizeof source, input) != sizeof source ||
        ftell(input) != sizeof source || fseek(input, 0, SEEK_SET))
        return 2;
    FILE *copy = fopen("/data/output", "w+");
    if (!copy)
        return 3;
    size_t count, total = 0;
    while ((count = fread(block, 1, sizeof block, input)) != 0) {
        if (fwrite(block, 1, count, copy) != count)
            return 4;
        total += count;
    }
    if (!feof(input) || ferror(input) || total != sizeof source ||
        fseek(copy, 0, SEEK_SET) || fread(check, 1, sizeof check, copy) != sizeof check ||
        memcmp(source, check, sizeof source))
        return 5;
    struct stat information;
    if (fstat(fileno(copy), &information) || information.st_size != sizeof source ||
        !S_ISREG(information.st_mode) || information.st_mtim.tv_sec <= 0 ||
        information.st_mtim.tv_nsec < 0 || information.st_mtim.tv_nsec >= 1000000000)
        return 6;
    if (ftruncate(fileno(copy), 100) || fstat(fileno(copy), &information) ||
        information.st_size != 100 || fclose(copy) || fclose(input))
        return 7;
    DIR *dir = opendir("/data");
    if (!dir)
        return 8;
    int found = 0;
    struct dirent *entry;
    while ((entry = readdir(dir)) != NULL) {
        found |= !strcmp(entry->d_name, "source") ? 1 : 0;
        found |= !strcmp(entry->d_name, "output") ? 2 : 0;
    }
    if (closedir(dir) || found != 3)
        return 9;
    FILE *output_only = fopen("/data/output", "w");
    errno = 0;
    if (!output_only || fread(block, 1, sizeof block, output_only) != 0 ||
        !ferror(output_only) || feof(output_only) || errno != EBADF ||
        fclose(output_only))
        return 10;
    char formatting[7];
    char *end;
    int (*volatile format)(char *, size_t, const char *, ...) = snprintf;
    if (format(formatting, sizeof formatting, "%#08x:%.*s", 0x1234U, 2, "test") != 11 ||
        strcmp(formatting, "0x0012") || strtol(" -0x10!", &end, 0) != -16 || *end != '!')
        return 11;
    time_t epoch = 0;
    char stamp[24];
    if (!gmtime(&epoch) || strftime(stamp, sizeof stamp, "%F %T", gmtime(&epoch)) != 19 ||
        strcmp(stamp, "1970-01-01 00:00:00"))
        return 12;
    int fd = open("/data/output", O_WRONLY);
    if (fd < 0 || write(fd, "ab", 2) != 2 || lseek(fd, 0, SEEK_SET) < 0)
        return 13;
    FILE *appended = fdopen(fd, "a");
    if (!appended || fputc('c', appended) == EOF || fclose(appended))
        return 14;
    fd = open("/data/output", O_RDONLY);
    if (fd < 0 || read(fd, block, 3) != 3 || memcmp(block, "abc", 3) || close(fd))
        return 15;
    printf("saeos C files: %s (%zu bytes)\n", "PASS", total);
    return 0;
}
