#include "hunin.h"

int main(void) {
    int checksum = 7;
    for (int i = 0; i < 60; ++i) checksum += i;
    char members[128];
    snprintf(members, sizeof members,
             "\"kind\":\"value\",\"name\":\"checksum\",\"unit\":\"count\",\"value\":%d",
             checksum);
    printf("%d\n", checksum);
    return hunin_observe(members) == 0 ? 0 : 1;
}
