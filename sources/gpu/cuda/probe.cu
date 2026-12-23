#include <cuda_runtime.h>
#include "trace.hpp"
#include <chrono>
#include <memory>
#include <thread>

#define CHECK(call) do { cudaError_t result = (call); if (result != cudaSuccess) \
    throw std::runtime_error(std::string(#call) + ": " + cudaGetErrorString(result)); } while (0)

constexpr int threads = 128, blocks = 128, count = threads * blocks, bytes = count * sizeof(unsigned);

__global__ void add(unsigned* values, unsigned stride, unsigned rounds) {
    unsigned i = (blockIdx.x * blockDim.x + threadIdx.x) * stride % count;
    unsigned value = values[i] + 155;
    for (unsigned step = 0; step < rounds; ++step) value = value * 1664525u + 1013904223u;
    values[i] = value;
}

static void ready(int driver, const std::string& withdrawal) {
    const char* signal = std::getenv("HUNIN_READY");
    const char* gate = std::getenv("HUNIN_GO");
    const char* limit = std::getenv("HUNIN_PREPARATION_MS");
    if (!signal || !gate || !limit || std::ifstream(signal) || std::ifstream(gate))
        throw std::runtime_error("missing or stale gate");
    long ms = std::strtol(limit,nullptr,10);
    if (ms <= 0 || ms > 86400000) throw std::runtime_error("invalid preparation deadline");
    auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
    std::ofstream file(signal);
    if (withdrawal.empty()) file << driver;
    else file << "!cuda.events " << withdrawal.substr(0,1024) << '\n';
    file.close();
    if (!file) throw std::runtime_error("cannot signal preparation");
    while (std::chrono::steady_clock::now() < deadline && std::ifstream(signal)) {
        std::ifstream input(gate);
        std::string message;
        if (std::getline(input,message,'\0') && message == "release" && input.eof()) return;
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    throw std::runtime_error("preparation expired");
}

struct RangeSession {
    bool initialized = false;
    CUpti_RangeProfiler_Object* profiler = nullptr;
    std::vector<uint8_t> available;
    std::vector<std::unique_ptr<MetricGroup>> groups;

    static const char* support(CUpti_Profiler_Support_Level level) {
        switch (level) {
        case CUPTI_PROFILER_CONFIGURATION_SUPPORTED: return "supported";
        case CUPTI_PROFILER_CONFIGURATION_DISABLED: return "disabled";
        case CUPTI_PROFILER_CONFIGURATION_UNSUPPORTED: return "unsupported";
        default: return "unknown";
        }
    }

    void prepare(CUcontext context, uint32_t contextId, int device, const char* selection) {
        if (!selection || !*selection) return;
        PARAM(start, Profiler_Initialize);
        CUPTI(cuptiProfilerInitialize(&start));
        initialized = true;
        PARAM(info, Profiler_DeviceSupported);
        info.cuDevice = device;
        info.api = CUPTI_PROFILER_RANGE_PROFILING;
        CUPTI(cuptiProfilerDeviceSupported(&info));
        std::ostringstream status;
        status << "\"kind\":\"gpu.activity\",\"name\":\"CUPTI range support\",\"scope\":\"configuration\""
               << ",\"device\":" << device << ",\"context\":" << contextId
               << ",\"support\":{\"overall\":" << quote(support(info.isSupported))
               << ",\"architecture\":" << quote(support(info.architecture))
               << ",\"sli\":" << quote(support(info.sli)) << ",\"vgpu\":" << quote(support(info.vGpu))
               << ",\"confidential_compute\":" << quote(support(info.confidentialCompute))
               << ",\"cmp\":" << quote(support(info.cmp)) << ",\"wsl\":" << quote(support(info.wsl)) << '}';
        trace::write(status.str());
        if (info.isSupported == CUPTI_PROFILER_CONFIGURATION_UNSUPPORTED ||
            info.isSupported == CUPTI_PROFILER_CONFIGURATION_DISABLED)
            throw std::runtime_error(std::string("CUPTI range profiling ") + support(info.isSupported));
        PARAM(chip, Device_GetChipName);
        chip.deviceIndex = device;
        CUPTI(cuptiDeviceGetChipName(&chip));
        PARAM(image, Profiler_GetCounterAvailability);
        image.ctx = context;
        CUPTI(cuptiProfilerGetCounterAvailability(&image));
        available.resize(image.counterAvailabilityImageSize);
        image.pCounterAvailabilityImage = available.data();
        CUPTI(cuptiProfilerGetCounterAvailability(&image));
        for (auto& names : split(selection,';')) {
            auto group = std::make_unique<MetricGroup>(chip.pChipName,available.data());
            auto n = group->schedule(names);
            trace::write("\"kind\":\"event\",\"name\":\"counter_schedule\",\"chip\":" + quote(chip.pChipName)
                + ",\"planned_pass\":" + std::to_string(groups.size())
                + ",\"metrics\":" + quote(names.c_str()) + ",\"required_passes\":" + std::to_string(n));
            if (n != 1) throw std::runtime_error("requested group needs " + std::to_string(n)
                + " passes, split into single-pass subsets and explicitly authorize replay");
            groups.push_back(std::move(group));
        }
        PARAM(enable, RangeProfiler_Enable);
        enable.ctx = context;
        CUPTI(cuptiRangeProfilerEnable(&enable));
        profiler = enable.pRangeProfilerObject;
        for (auto& group : groups) group->prepare(profiler);
        groups.front()->configure();
        trace::write("\"kind\":\"gpu.activity\",\"name\":\"counter_access\",\"mode\":\"CUPTI_UserReplay\","
            "\"scope\":\"selected context\",\"range_profiler_enabled\":true,\"prepared_groups\":" +
            std::to_string(groups.size()) + ",\"device\":" + std::to_string(device) +
            ",\"context\":" + std::to_string(contextId));
    }

    void close() {
        if (profiler) {
            PARAM(stop, RangeProfiler_Disable);
            stop.pRangeProfilerObject = profiler;
            CUPTI(cuptiRangeProfilerDisable(&stop));
            profiler = nullptr;
        }
        groups.clear();
        if (initialized) {
            PARAM(done, Profiler_DeInitialize);
            CUPTI(cuptiProfilerDeInitialize(&done));
            initialized = false;
        }
    }
    ~RangeSession() {
        try { close(); } catch (...) {} // Preserve the original failure when unwinding.
    }
};

static void run(unsigned stride, unsigned rounds) {
    const char* path = std::getenv("HUNIN_STREAM");
    const bool held = path != nullptr;
    RangeSession session;
    std::string withdrawal;
    auto arm = [&](auto setup) {
        if (!path) return;
        try { setup(); }
        catch (const std::exception& error) {
            auto optional = std::getenv("HUNIN_OPTIONAL");
            if (!optional || std::string(optional) != "cuda.events") throw;
            // A workload error or failed teardown cannot be treated as missing
            // observations. Only roll back our own instrumentation before work.
            session.close();
            trace::disable();
            std::lock_guard<std::mutex> guard(trace::lock);
            if (trace::stream.is_open()) trace::stream.close();
            withdrawal = error.what();
            if (withdrawal.empty()) withdrawal = "CUPTI unavailable";
            path = nullptr;
        }
    };
    arm([&] { trace::open(path); });
    int device, driver, runtime, devices;
    CHECK(cudaGetDeviceCount(&devices));
    CHECK(cudaGetDevice(&device));
    CHECK(cudaDriverGetVersion(&driver));
    CHECK(cudaRuntimeGetVersion(&runtime));
    cudaDeviceProp prop{};
    for (int i = 0; i < devices; ++i) {
        cudaDeviceProp item{};
        CHECK(cudaGetDeviceProperties(&item,i));
        if (i == device) prop = item;
        std::ostringstream row;
        row << "\"kind\":\"gpu.activity\",\"name\":\"CUDA device\",\"scope\":\"visible device\""
            << ",\"device\":" << i << ",\"device_name\":" << quote(item.name)
            << ",\"uuid\":\"" << hexBytes(reinterpret_cast<const uint8_t*>(item.uuid.bytes),16)
            << "\",\"compute_capability\":[" << item.major << ',' << item.minor << "],\"sm_count\":" << item.multiProcessorCount
            << ",\"warp_size\":" << item.warpSize << ",\"max_threads_per_sm\":" << item.maxThreadsPerMultiProcessor
            << ",\"registers_per_sm\":" << item.regsPerMultiprocessor << ",\"shared_bytes_per_sm\":" << item.sharedMemPerMultiprocessor
            << ",\"pci_domain\":" << item.pciDomainID << ",\"pci_bus\":" << item.pciBusID
            << ",\"pci_device\":" << item.pciDeviceID << ",\"driver\":" << driver << ",\"runtime\":" << runtime
            << ",\"selected\":" << (i == device ? "true" : "false");
        trace::write(row.str());
    }
    CHECK(cudaSetDevice(device));
    cudaFuncAttributes attrs{};
    int activeBlocks;
    CHECK(cudaFuncGetAttributes(&attrs,add));
    CHECK(cudaOccupancyMaxActiveBlocksPerMultiprocessor(&activeBlocks,add,threads,0));
    cudaStream_t stream, peer;
    CHECK(cudaStreamCreateWithFlags(&stream,cudaStreamNonBlocking));
    CHECK(cudaStreamCreateWithFlags(&peer,cudaStreamNonBlocking));
    cudaEvent_t start, end, peerDone;
    CHECK(cudaEventCreate(&start));
    CHECK(cudaEventCreate(&end));
    CHECK(cudaEventCreate(&peerDone));
    CUcontext ctx = nullptr;
    if (cuCtxGetCurrent(&ctx) != CUDA_SUCCESS || !ctx) throw std::runtime_error("no CUDA context");
    uint32_t context = 0, streamId = 0, peerId = 0;
    arm([&] {
        CUPTI(cuptiGetContextId(ctx,&context));
        CUPTI(cuptiGetStreamIdEx(ctx,stream,0,&streamId));
        CUPTI(cuptiGetStreamIdEx(ctx,peer,0,&peerId));
        session.prepare(ctx,context,device,std::getenv("HUNIN_GPU_PASSES"));
    });
    if (held) ready(driver,withdrawal);
    const size_t passes = session.groups.empty() ? 1 : session.groups.size();
    for (size_t p = 0; p < passes; ++p) {
        auto metrics = session.groups.empty() ? nullptr : session.groups[p].get();
        if (metrics && p) metrics->configure();
        std::vector<unsigned> input(count), output(count), other(count);
        for (unsigned i = 0; i < count; ++i) input[i] = 1002 + i;
        unsigned *buffer, *second;
        CHECK(cudaMalloc(&buffer,bytes));
        CHECK(cudaMalloc(&second,bytes));
        CHECK(cudaMemcpy(buffer,input.data(),bytes,cudaMemcpyHostToDevice));
        CHECK(cudaMemcpy(second,input.data(),bytes,cudaMemcpyHostToDevice));
        cudaGraph_t graph;
        cudaGraphNode_t a,b;
        cudaGraphExec_t exec;
        CHECK(cudaGraphCreate(&graph,0));
        cudaKernelNodeParams params{};
        void* args[] = {&buffer,&stride,&rounds};
        params.func = reinterpret_cast<void*>(add);
        params.gridDim = dim3(blocks);
        params.blockDim = dim3(threads);
        params.kernelParams = args;
        CHECK(cudaGraphAddKernelNode(&a,graph,nullptr,0,&params));
        CHECK(cudaGraphAddKernelNode(&b,graph,&a,1,&params));
        CHECK(cudaGraphInstantiate(&exec,graph,0));
        uint64_t firstId = 0, secondId = 0;
        uint32_t graphId = 0, execId = 0;
        if (path) {
            CUPTI(cuptiGetGraphNodeId(a,&firstId));
            CUPTI(cuptiGetGraphNodeId(b,&secondId));
            CUPTI(cuptiGetGraphId(graph,&graphId));
            CUPTI(cuptiGetGraphExecId(exec,&execId));
        }
        std::ostringstream state;
        state << "\"device\":" << device << ",\"context\":" << context
              << ",\"grid\":[" << blocks << ",1,1],\"block\":[" << threads << ",1,1]"
              << ",\"workload_state\":{\"input\":\"uint32[16384] = index + 1002\",\"stride\":" << stride
              << ",\"rounds\":" << rounds << ",\"graph_nodes\":2,\"graph_launches\":2,\"direct_launches\":2,"
              << "\"state\":\"fresh allocations initialized from host, caches uncontrolled\"}";
        auto submit = [&](unsigned op, cudaStream_t queue, uint32_t id, unsigned* values) {
            auto token = p * 4 + op;
            std::ostringstream row;
            row << "\"kind\":\"gpu.activity\",\"name\":\"application submission\",\"role\":\"application\",\"operation_id\":"
                << token << ",\"stream\":" << id << "," << state.str();
            if (!values)
                row << ",\"scope\":\"graph\",\"graph\":" << graphId << ",\"graph_exec\":" << execId
                    << ",\"graph_launch\":" << token << ",\"nodes\":[" << firstId << "," << secondId
                    << "],\"dependencies\":[[" << firstId << "," << secondId << "]]";
            else row << ",\"scope\":\"kernel\",\"kernel\":\"add\"";
            if (path) CUPTI(cuptiActivityPushExternalCorrelationId(CUPTI_EXTERNAL_CORRELATION_KIND_CUSTOM0,token));
            if (!values) CHECK(cudaGraphLaunch(exec,queue));
            else {
                add<<<blocks,threads,0,queue>>>(values,stride,rounds);
                CHECK(cudaGetLastError());
            }
            if (path) {
                uint64_t actual;
                CUPTI(cuptiActivityPopExternalCorrelationId(CUPTI_EXTERNAL_CORRELATION_KIND_CUSTOM0,&actual));
                if (actual != token) throw std::runtime_error("unmatched CUPTI submission");
                trace::write(row.str());
            }
        };
        const char* range = "checked-graph-and-direct";
        if (metrics) metrics->begin(range);
        CHECK(cudaEventRecord(start,stream));
        submit(1,stream,streamId,nullptr);
        submit(2,peer,peerId,second);
        CHECK(cudaEventRecord(peerDone,peer));
        submit(3,stream,streamId,nullptr);
        submit(4,stream,streamId,buffer);
        CHECK(cudaStreamWaitEvent(stream,peerDone,0));
        CHECK(cudaEventRecord(end,stream));
        CHECK(cudaEventSynchronize(end));
        if (metrics) metrics->end();
        float elapsed;
        CHECK(cudaEventElapsedTime(&elapsed,start,end));
        CHECK(cudaMemcpy(output.data(),buffer,bytes,cudaMemcpyDeviceToHost));
        CHECK(cudaMemcpy(other.data(),second,bytes,cudaMemcpyDeviceToHost));
        CHECK(cudaGraphExecDestroy(exec));
        CHECK(cudaGraphDestroy(graph));
        CHECK(cudaFree(buffer));
        CHECK(cudaFree(second));
        bool valid = true;
        for (unsigned i = 0; i < count; ++i) {
            unsigned expected = input[i];
            for (unsigned j = 0; j < 5; ++j) {
                expected += 155;
                for (unsigned r = 0; r < rounds; ++r) expected = 1664525u * expected + 1013904223u;
                if (!j && other[i] != expected) valid = false;
            }
            if (output[i] != expected) valid = false;
        }
        std::string checks = std::string("\"checks\":{\"all_elements\":") + (valid ? "true" : "false")
            + ",\"first\":" + std::to_string(output[0]) + "}";
        std::ostringstream interval;
        interval << "\"kind\":\"value\",\"name\":\"cuda_interval\",\"unit\":\"ms\",\"scope\":\"stream\","
                 << state.str() << "," << checks << ",\"driver\":" << driver
                 << ",\"value\":" << std::setprecision(9) << elapsed << ",\"stream\":" << streamId
                 << ",\"operation\":\"graphs, direct dispatch and peer wait\",\"kernel\":\"add\""
                 << ",\"registers_per_thread\":" << attrs.numRegs << ",\"static_shared_bytes\":" << attrs.sharedSizeBytes
                 << ",\"theoretical_blocks_per_sm\":" << activeBlocks << ",\"threads_per_block\":" << threads
                 << ",\"max_threads_per_sm\":" << prop.maxThreadsPerMultiProcessor
                 << ",\"warp_size\":" << prop.warpSize << ",\"sm_count\":" << prop.multiProcessorCount;
        trace::write(interval.str());
        if (metrics) metrics->report(range,[&](const std::string& row) {
            trace::write(row + "," + state.str() + "," + checks + ",\"replay_key\":\"graph-pair-with-peer-and-direct\",\"requested_access\":\"6 dispatches of 16384 uint32 reads and writes\",\"requested_bytes\":" + std::to_string(12 * bytes));
        });
        if (!valid) throw std::runtime_error("CUDA result mismatch");
        if (path) trace::finish(p + 1 == passes, checks);
        if (p + 1 == passes) std::cout << output[0] << '\n';
    }
    session.close();
    CHECK(cudaEventDestroy(start));
    CHECK(cudaEventDestroy(end));
    CHECK(cudaEventDestroy(peerDone));
    CHECK(cudaStreamDestroy(peer));
    CHECK(cudaStreamDestroy(stream));
}

int main(int argc, char** argv) {
    try {
        std::string mode = argc > 1 ? argv[1] : "baseline";
        if (mode != "baseline" && mode != "strided" && mode != "arithmetic")
            throw std::runtime_error("expected baseline, strided or arithmetic");
        run(mode == "strided" ? 17 : 1, mode == "arithmetic" ? 64 : 0);
    } catch (const std::exception& error) {
        try { trace::disable(); } catch (...) {}
        std::cerr << error.what() << '\n';
        return 1;
    }
}
