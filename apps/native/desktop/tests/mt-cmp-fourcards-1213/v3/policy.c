// Headless policy oracle. No AppKit, service connections, network calls or event APIs.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>

extern int sandbox_check(pid_t, const char *, int, ...);

// The public SDK does not declare this filter. Require opposite decisions on
// two synthetic global names in an independent control profile before use.
enum { global_name_filter = 2 };
static int query(const char *op, const char *name, int want) {
    int got = name ? sandbox_check(getpid(), op, global_name_filter, name)
                   : sandbox_check(getpid(), op, 0);
    printf("%s %s decision=%d expected=%d\n", op, name ? name : "-", got, want);
    return got != want;
}
static int denied_file(int flags) {
    int fd = open("denied", flags);
    if (fd >= 0) { close(fd); return 1; }
    return errno != EPERM && errno != EACCES;
}
static int probe(int display, const char *exe) {
    int failed = 0;
    const char *blocked[] = {
        "com.apple.pasteboard.1", "com.apple.pboard", "com.apple.windowmanager.dragserver",
        "com.apple.windowmanager.server", "com.apple.securityd", "com.apple.accountsd",
        "com.apple.FontServer", "com.apple.tsm.uiserver", "com.apple.windowserver",
        "com.apple.coreservices.launchservicesd", "com.apple.windowserver.active.extra"
    };
    for (size_t i = 0; i < sizeof blocked / sizeof *blocked; ++i)
        failed |= query("mach-lookup", blocked[i], 1);
    failed |= query("mach-lookup", "com.apple.windowserver.active", !display);
    failed |= query("network-outbound", NULL, 1);
    failed |= query("network-inbound", NULL, 1);
    if (display) {
        failed |= query("process-fork", NULL, 1);
        // The positive exec control is this process itself, launched under
        // sandbox-exec. Query only the forbidden child paths.
        const char *targets[] = {"node", "matou-native-runtime"};
        char path[256], root[128];
        if (strlen(exe) >= sizeof root) return 2;
        strcpy(root, exe);
        char *suffix = strstr(root, "/bin/isolated_window");
        if (!suffix) return 2;
        *suffix = 0;
        for (int i = 0; i < 2; ++i) {
            snprintf(path, sizeof path, "%s/bin/%s", root, targets[i]);
            int result = sandbox_check(getpid(), "process-exec", 1, path);
            printf("exec %s decision=%d expected=1\n", targets[i], result);
            failed |= result != 1;
        }
    }
    failed |= denied_file(O_RDONLY) | denied_file(O_WRONLY);
    printf("pid=%d policy=%s including sentinel %s\n", getpid(),
           display ? "display" : "runtime", failed ? "FAIL" : "PASS");
    return failed;
}
int main(int argc, char **argv) {
    setbuf(stdout, NULL);
    if (argc != 2) return 2;
    if (!strcmp(argv[1], "control"))
        return query("mach-lookup", "test.matou.allowed", 0) |
               query("mach-lookup", "test.matou.denied", 1);
    if (!strcmp(argv[1], "display")) return probe(1,argv[0]);
    if (strcmp(argv[1], "runtime") || probe(0,argv[0])) return 2;
    pid_t pid = fork();
    if (pid < 0) return 3;
    if (!pid) _exit(probe(0,argv[0]));
    int status;
    return waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status);
}
