// Host-only CUPTI queries. No CUDA context, profiler session or workload.
#include "metrics.hpp"
#include <fstream>

int main(int argc, char** argv) {
    try {
        if (argc == 1) {
            PARAM(chips, Profiler_Host_GetSupportedChips);
            CUPTI(cuptiProfilerHostGetSupportedChips(&chips));
            for (size_t i = 0; i < chips.numChips; ++i) std::cout << chips.ppChipNames[i] << '\n';
        } else if (argc == 2) {
            MetricGroup(argv[1]).list();
        } else if (argc == 4 && std::string(argv[1]) == "--describe") {
            MetricGroup(argv[2]).describe(argv[3]);
        } else if (argc == 5 && std::string(argv[1]) == "--read") {
            std::ifstream input(argv[4],std::ios::binary | std::ios::ate);
            std::streamoff size = input.tellg();
            if (size <= 0 || size > (8 << 20)) throw std::runtime_error("invalid counter data length");
            std::vector<uint8_t> image(size);
            input.seekg(0);
            if (!input.read(reinterpret_cast<char*>(image.data()),size))
                throw std::runtime_error("cannot read counter image");
            MetricGroup(argv[2]).reopen(argv[3],std::move(image),[](const std::string& row) {
                std::cout << "{" << row << "}\n";
            });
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
