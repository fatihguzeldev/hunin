#include "hunin.h"

int main(void) {
    if (hunin_observe("\"kind\":\"start\",\"name\":\"work\",\"operation\":\"work-1\"")) return 1;
    int checksum = 7;
    for (int i = 0; i < 60; ++i) checksum += i;
    if (hunin_observe("\"kind\":\"end\",\"name\":\"work\",\"operation\":\"work-1\"")) return 1;
    if (hunin_observe("\"kind\":\"custom\",\"name\":\"batch\",\"value\":{\"items\":1},"
                      "\"fields\":{\"value.items\":{\"unit\":\"count\",\"meaning\":\"completed items\"}}")) return 1;
    char members[128];
    snprintf(members, sizeof members,
             "\"kind\":\"value\",\"name\":\"checksum\",\"unit\":\"count\",\"value\":%d",
             checksum);
    printf("%d\n", checksum);
    return hunin_observe(members) == 0 ? 0 : 1;
}
