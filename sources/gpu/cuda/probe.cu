// A single stream and a single kernel. CUDA events bound a stream interval,
// including any scheduling delay. They cannot establish active cycles.
#include <cuda_runtime.h>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <string>
#include <thread>
#ifdef _WIN32
#include <process.h>
#define getpid _getpid
#else
#include <unistd.h>
#endif

#define CHECK(x) do { cudaError_t e = (x); if (e != cudaSuccess) { \
    std::fprintf(stderr, "%s: %s\n", #x, cudaGetErrorString(e)); return 1; } } while (0)

__global__ void add(int *value) {
    if (threadIdx.x == 0) *value += 777;
}

int main() {
    const char *path = std::getenv("HUNIN_STREAM");
    int device, driver, activeBlocks;
    cudaDeviceProp prop;
    cudaFuncAttributes attrs;
    cudaStream_t stream;
    cudaEvent_t start, end;
    CHECK(cudaGetDevice(&device));
    CHECK(cudaGetDeviceProperties(&prop, device));
    CHECK(cudaDriverGetVersion(&driver));
    CHECK(cudaFuncGetAttributes(&attrs, add));
    CHECK(cudaOccupancyMaxActiveBlocksPerMultiprocessor(&activeBlocks, add, 128, 0));
    CHECK(cudaStreamCreate(&stream));
    CHECK(cudaEventCreate(&start));
    CHECK(cudaEventCreate(&end));
    int *buffer;
    CHECK(cudaMalloc(&buffer, sizeof(int)));
    int value = 1000;
    CHECK(cudaMemcpy(buffer, &value, sizeof(value), cudaMemcpyHostToDevice));
    if (path) {
        const char *readyPath = std::getenv("HUNIN_READY");
        const char *gatePath = std::getenv("HUNIN_GO");
        const char *limit = std::getenv("HUNIN_PREPARATION_MS");
        if (!readyPath || !gatePath || !limit || std::ifstream(readyPath) || std::ifstream(gatePath))
            return 1;
        const long ms = std::strtol(limit, nullptr, 10);
        if (ms <= 0 || ms > 86400000) return 1;
        const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
        std::ofstream ready(readyPath);
        ready << driver;
        ready.close();
        if (!ready) return 1;
        for (;;) {
            if (std::chrono::steady_clock::now() >= deadline || !std::ifstream(readyPath)) return 1;
            std::ifstream gate(gatePath);
            std::string message;
            if (gate >> message && message == "release") break;
            std::this_thread::sleep_for(std::chrono::milliseconds(1));
        }
    }
    CHECK(cudaEventRecord(start, stream));
    add<<<1,128,0,stream>>>(buffer);
    CHECK(cudaGetLastError());
    CHECK(cudaEventRecord(end, stream));
    CHECK(cudaEventSynchronize(end));
    float elapsed;
    CHECK(cudaEventElapsedTime(&elapsed, start, end));
    CHECK(cudaMemcpy(&value, buffer, sizeof(value), cudaMemcpyDeviceToHost));
    std::printf("%d\n", value);
    if (path) {
        std::ofstream out(path, std::ios::app);
        out << "{\"kind\":\"value\",\"name\":\"cuda_interval\",\"unit\":\"ms\",\"scope\":\"stream\","
            << "\"pid\":" << getpid() << ",\"device\":" << device << ",\"driver\":" << driver
            << ",\"value\":" << elapsed << ",\"stream\":1,\"operation\":\"dispatch-1\",\"kernel\":\"add\""
            << ",\"registers_per_thread\":" << attrs.numRegs
            << ",\"static_shared_bytes\":" << attrs.sharedSizeBytes
            << ",\"theoretical_blocks_per_sm\":" << activeBlocks
            << ",\"threads_per_block\":128,\"max_threads_per_sm\":" << prop.maxThreadsPerMultiProcessor
            << ",\"warp_size\":" << prop.warpSize << ",\"sm_count\":" << prop.multiProcessorCount
            << ",\"pci_domain\":" << prop.pciDomainID << ",\"pci_bus\":" << prop.pciBusID
            << ",\"pci_device\":" << prop.pciDeviceID << "}\n";
        out << "{\"kind\":\"event\",\"name\":\"gpu_pass_end\",\"pass\":0,\"complete\":true,\"pid\":" << getpid() << "}\n";
        out.close();
        if (!out) return 1;
    }
    CHECK(cudaFree(buffer));
    CHECK(cudaEventDestroy(start));
    CHECK(cudaEventDestroy(end));
    CHECK(cudaStreamDestroy(stream));
}
