#include <chrono>
#include <cstdint>
#include <ctime>
#include <cstdio>
#include <sys/resource.h>
#include <unistd.h>
volatile std::uint64_t result;
__attribute__((noinline)) std::uint64_t render_block(std::uint64_t n) {
    for (std::uint64_t i=0; i<1000000; ++i) n=(n*6364136223846793005ULL+1442695040888963407ULL)^i;
    return n;
}
int main(int argc, char** argv) {
    std::puts("ready"); std::fflush(stdout); if(std::getchar()!='g') return 2;
    auto start=std::chrono::steady_clock::now(); std::uint64_t count=0,n=1;
    auto now = start;
    const auto minimum = start + std::chrono::seconds(3);
    const auto deadline = start + std::chrono::seconds(20);
    // the macos caller needs the target alive through its post-sample resource read.
    // a busy shared runner may deliver much less cpu time than wall time.
    while (now < deadline && (now < minimum || std::clock() <= CLOCKS_PER_SEC ||
           (argc == 2 && access(argv[1], F_OK) != 0))) {
        n = render_block(n);
        ++count;
        now = std::chrono::steady_clock::now();
    }
    result=n; rusage usage{}; getrusage(RUSAGE_SELF,&usage);
    std::printf("%llu %llu %lld\n",(unsigned long long)count,(unsigned long long)n,(long long)(usage.ru_utime.tv_sec*1000000LL+usage.ru_utime.tv_usec+usage.ru_stime.tv_sec*1000000LL+usage.ru_stime.tv_usec));
}
