#include <stdint.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>
volatile uint64_t result;
__attribute__((noinline)) uint64_t render_block(uint64_t n) {
    for (uint64_t i=0; i<1000000; ++i) n=(n*6364136223846793005ULL+1442695040888963407ULL)^i;
    return n;
}
int main(int argc, char** argv) {
    puts("ready"); fflush(stdout); if(getchar()!='g') return 2;
    struct timespec start,now; clock_gettime(CLOCK_MONOTONIC,&start); uint64_t n=1;
    int64_t elapsed_ns;
    do {
        n=render_block(n);
        clock_gettime(CLOCK_MONOTONIC,&now);
        elapsed_ns=(now.tv_sec-start.tv_sec)*1000000000LL+now.tv_nsec-start.tv_nsec;
    } while(elapsed_ns < 3000000000LL ||
            (argc == 2 && elapsed_ns < 20000000000LL && access(argv[1], F_OK) != 0));
    result=n;printf("%llu\n",(unsigned long long)n);return 0;
}
