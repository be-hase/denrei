/* Claude Code in a terminal, for the tests of what the daemon closes for a device: a process of
 * its own with a controlling terminal. Built as a file named `claude`, it looks like Claude
 * Code's.
 *
 *   claude <directory> [stubborn] [no-terminal]
 *
 * Prints the pid of the process in the terminal once that is set up. That one ends when it is asked
 * to (SIGTERM), as Claude Code does: with status 143, its session record (<directory>/<pid>.json)
 * removed. `stubborn`: it stays. `no-terminal`: it has none. This process stands for the
 * terminal: it reads what is written there, and ends as the other one did.
 */
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>
#include <util.h>

static char record[4096];

static void end(int sig) {
    (void)sig;
    unlink(record);
    _exit(143);
}

int main(int argc, char **argv) {
    int stubborn = 0, terminal = 1, fd = -1, ready[2];
    if (argc < 2 || pipe(ready) != 0) return 2;
    for (int i = 2; i < argc; i++) {
        if (strcmp(argv[i], "stubborn") == 0) stubborn = 1;
        if (strcmp(argv[i], "no-terminal") == 0) terminal = 0;
    }
    pid_t pid = terminal ? forkpty(&fd, NULL, NULL, NULL) : fork();
    if (pid < 0) return 2;
    if (pid == 0) {
        if (!terminal) setsid();
        snprintf(record, sizeof record, "%s/%d.json", argv[1], (int)getpid());
        signal(SIGTERM, stubborn ? SIG_IGN : end);
        close(ready[0]);
        if (write(ready[1], "r", 1) != 1) _exit(2);
        close(ready[1]);
        for (int i = 0; i < 600; i++) sleep(1);
        _exit(0);
    }
    char c;
    close(ready[1]);
    if (read(ready[0], &c, 1) != 1) return 2;
    printf("%d\n", (int)pid);
    fflush(stdout);
    int status = 0;
    waitpid(pid, &status, 0);
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}
