#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>
#include <stdlib.h>
#include <sys/stat.h>
extern int sandbox_check(pid_t, const char *, int, ...);

int main(int argc, char **argv) {
    if (argc != 3) return 1;
    if (strcmp(argv[2], "parent") == 0) {
        pid_t pid = fork();
        if (pid < 0) return 2;
        if (pid == 0) {
            execl(argv[0], argv[0], argv[1], "child", NULL);
            _exit(2);
        }
        int status;
        if (waitpid(pid, &status, 0) != pid || !WIFEXITED(status)) return 2;
        return WEXITSTATUS(status);
    }
    char path[] = "temp.XXXXXX";
    if (!mkdtemp(path)) return 7;
    if (chmod(path, 0700) || chdir(path)) return 8;
    if (open("state", O_CREAT | O_RDWR, 0600) < 0) return 9;
    if (open(argv[1], O_RDONLY) >= 0 || errno != EPERM) return 3;
    if (open(argv[1], O_WRONLY) >= 0 || errno != EPERM) return 4;
    if (sandbox_check(getpid(), "network-outbound", 0) != 1) return 5;
    if (sandbox_check(getpid(), "mach-lookup", 0) != 1) return 6;
    puts("child sentinel read/write denied; network and mach lookup denied");
    return 0;
}
