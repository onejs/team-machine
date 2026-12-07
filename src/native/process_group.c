#include <stdint.h>
#include <stdlib.h>
#include <sys/sysctl.h>

int tm_process_group_live(pid_t pgid) {
    int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_PGRP, pgid};
    size_t size = 0;
    if (sysctl(mib, 4, NULL, &size, NULL, 0) != 0)
        return -1;
    if (size > SIZE_MAX - 16 * sizeof(struct kinfo_proc))
        return -1;
    size += 16 * sizeof(struct kinfo_proc);
    struct kinfo_proc *members = malloc(size);
    if (members == NULL)
        return -1;
    if (sysctl(mib, 4, members, &size, NULL, 0) != 0 ||
        size % sizeof(*members) != 0) {
        free(members);
        return -1;
    }
    int live = 0;
    for (size_t i = 0; i < size / sizeof(*members); ++i) {
        if (members[i].kp_proc.p_stat != SZOMB) {
            live = 1;
            break;
        }
    }
    free(members);
    return live;
}
