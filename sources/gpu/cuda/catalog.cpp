// Host-only CUPTI queries. No CUDA context, profiler session or workload.
#include "metrics.hpp"

int main(int argc, char** argv) {
    try {
        if (argc == 1) {
            PARAM(chips, Profiler_Host_GetSupportedChips);
            CUPTI(cuptiProfilerHostGetSupportedChips(&chips));
            for (size_t i = 0; i < chips.numChips; ++i) std::cout << chips.ppChipNames[i] << '\n';
        } else if (argc == 2) {
            MetricGroup(argv[1]).list();
        } else {
            for (int k = 2; k < argc; ++k) {
                auto passes = MetricGroup(argv[1]).schedule(argv[k]);
                std::cout << "{\"metrics\":" << quote(argv[k]) << ",\"passes\":" << passes << "}\n";
            }
        }
    } catch (const std::exception& error) {
        std::cerr << error.what() << '\n';
        return 1;
    }
}
