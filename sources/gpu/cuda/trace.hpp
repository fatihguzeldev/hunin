#pragma once
#include "metrics.hpp"
#include <atomic>
#include <cstdlib>
#include <fstream>
#include <mutex>
#ifdef _WIN32
#include <process.h>
#define getpid _getpid
#else
#include <unistd.h>
#endif

// One CUPTI subscriber in the prepared process. A pass ends only after work
// has synchronized and the profiler has drained its asynchronous callbacks.
namespace trace {
inline std::ofstream stream;
inline std::mutex lock;
inline size_t pass = 0;
inline std::atomic<size_t> loss{0};
inline std::vector<CUpti_ActivityKind> enabled;
inline unsigned long long seq = 0;
inline CUpti_SubscriberHandle subscriber = nullptr;
inline bool registered = false;

inline void write(const std::string& fields) {
    std::lock_guard<std::mutex> guard(lock);
    if (!stream.is_open()) return;
    stream << "{\"pid\":" << getpid() << ",\"pass\":" << pass << ",\"pass_order\":" << pass
           << ",\"execution\":" << (pass + 1) << ",\"replay\":" << (pass ? "true" : "false")
           << ",\"sequence\":" << ++seq << ",\"decoder\":\"cupti-12.9-v1\"," << fields << "}" << std::endl;
    if (!stream) throw std::runtime_error("GPU stream write failed");
}

inline void interval(std::ostream& row, uint64_t begin, uint64_t end) {
    if (begin && end >= begin)
        row << ",\"start_ns\":" << begin << ",\"end_ns\":" << end << ",\"duration_ns\":" << end - begin;
    else
        row << ",\"reason\":\"CUPTI timestamp unavailable\"";
}

inline void execution(std::ostream& row, uint32_t device, uint32_t context, uint32_t streamId,
                      uint32_t correlation, uint32_t graph, uint64_t node) {
    row << ",\"device\":" << device << ",\"context\":" << context
        << ",\"stream\":" << streamId << ",\"correlation\":" << correlation;
    if (graph) row << ",\"graph\":" << graph << ",\"graph_launch_correlation\":" << correlation;
    if (node) row << ",\"node\":" << node;
}

inline void activity(const CUpti_Activity* record) {
    std::ostringstream row;
    row << "\"clock\":\"CUPTI\",\"activity_kind\":" << record->kind;
    switch (record->kind) {
    case CUPTI_ACTIVITY_KIND_DEVICE: {
        auto& r = *reinterpret_cast<const CUpti_ActivityDevice5*>(record);
        if (!r.isCudaVisible) return;
        row << ",\"kind\":\"gpu.activity\",\"name\":\"CUPTI device\",\"scope\":\"visible device\""
            << ",\"device\":" << r.id << ",\"device_name\":" << quote(r.name)
            << ",\"uuid\":\"" << hexBytes(reinterpret_cast<const uint8_t*>(r.uuid.bytes),16)
            << "\",\"global_memory_bytes\":" << r.globalMemorySize
            << ",\"nominal_global_bandwidth_kB_per_s\":" << r.globalMemoryBandwidth
            << ",\"l2_cache_bytes\":" << r.l2CacheSize << ",\"copy_engines\":" << r.numMemcpyEngines
            << ",\"max_warps_per_sm\":" << r.maxWarpsPerMultiprocessor
            << ",\"max_blocks_per_sm\":" << r.maxBlocksPerMultiprocessor
            << ",\"max_registers_per_block\":" << r.maxRegistersPerBlock
            << ",\"max_shared_bytes_per_block\":" << r.maxSharedMemoryPerBlock
            << ",\"mig_enabled\":" << (r.isMigEnabled ? "true" : "false");
        if (r.isMigEnabled) {
            if (r.gpuInstanceId != UINT32_MAX) row << ",\"gpu_instance\":" << r.gpuInstanceId;
            if (r.computeInstanceId != UINT32_MAX) row << ",\"compute_instance\":" << r.computeInstanceId;
            row << ",\"mig_uuid\":\"" << hexBytes(reinterpret_cast<const uint8_t*>(r.migUuid.bytes),16) << "\"";
        }
        break;
    }
    case CUPTI_ACTIVITY_KIND_CONTEXT: {
        auto& r = *reinterpret_cast<const CUpti_ActivityContext3*>(record);
        row << ",\"kind\":\"gpu.activity\",\"name\":\"CUDA context\",\"scope\":\"context\""
            << ",\"device\":" << r.deviceId << ",\"context\":" << r.contextId
            << ",\"green_context\":" << (r.isGreenContext ? "true" : "false")
            << ",\"null_stream\":" << r.nullStreamId << ",\"compute_api\":" << r.computeApiKind;
        if (r.parentContextId) row << ",\"parent_context\":" << r.parentContextId;
        if (r.isGreenContext) row << ",\"assigned_sm_count\":" << r.numMultiprocessors;
        break;
    }
    case CUPTI_ACTIVITY_KIND_RUNTIME:
    case CUPTI_ACTIVITY_KIND_DRIVER: {
        auto& r = *reinterpret_cast<const CUpti_ActivityAPI*>(record);
        bool runtime = record->kind == CUPTI_ACTIVITY_KIND_RUNTIME;
        const char* name = nullptr;
        CUPTI(cuptiGetCallbackName(runtime ? CUPTI_CB_DOMAIN_RUNTIME_API : CUPTI_CB_DOMAIN_DRIVER_API,
                                   r.cbid, &name));
        row << ",\"kind\":\"gpu.activity\",\"name\":" << quote(name)
            << ",\"role\":\"api\",\"scope\":\"host API\",\"api_domain\":" << (runtime ? "\"runtime\"" : "\"driver\"")
            << ",\"api_result\":" << r.returnValue << ",\"worker\":" << r.threadId
            << ",\"native_pid\":" << r.processId << ",\"correlation\":" << r.correlationId;
        interval(row,r.start,r.end);
        break;
    }
    case CUPTI_ACTIVITY_KIND_EXTERNAL_CORRELATION: {
        auto& r = *reinterpret_cast<const CUpti_ActivityExternalCorrelation*>(record);
        if (r.externalKind != CUPTI_EXTERNAL_CORRELATION_KIND_CUSTOM0) return;
        row << ",\"kind\":\"gpu.activity\",\"name\":\"external correlation\",\"scope\":\"submission\""
            << ",\"correlation\":" << r.correlationId << ",\"operation_id\":" << r.externalId;
        break;
    }
    case CUPTI_ACTIVITY_KIND_CONCURRENT_KERNEL: {
        auto& r = *reinterpret_cast<const CUpti_ActivityKernel9*>(record);
        row << ",\"kind\":\"gpu.activity\",\"scope\":\"kernel\",\"role\":\"kernel\",\"name\":" << quote(r.name)
            << ",\"kernel\":" << quote(r.name) << ",\"dispatch\":" << r.gridId
            << ",\"grid\":[" << r.gridX << ',' << r.gridY << ',' << r.gridZ
            << "],\"block\":[" << r.blockX << ',' << r.blockY << ',' << r.blockZ
            << "],\"registers_per_thread\":" << r.registersPerThread
            << ",\"static_shared_bytes\":" << r.staticSharedMemory
            << ",\"dynamic_shared_bytes\":" << r.dynamicSharedMemory
            << ",\"shared_memory_executed\":" << r.sharedMemoryExecuted
            << ",\"local_bytes_per_thread\":" << r.localMemoryPerThread
            << ",\"local_bytes_total\":" << r.localMemoryTotal_v2;
        if (r.queued) row << ",\"queued_ns\":" << r.queued;
        if (r.submitted) row << ",\"submitted_ns\":" << r.submitted;
        if (r.completed) row << ",\"completed_ns\":" << r.completed;
        execution(row,r.deviceId,r.contextId,r.streamId,r.correlationId,r.graphId,r.graphNodeId);
        interval(row,r.start,r.end);
        break;
    }
    case CUPTI_ACTIVITY_KIND_MEMCPY: {
        auto& r = *reinterpret_cast<const CUpti_ActivityMemcpy6*>(record);
        static const char* directions[] = {"unknown","host-to-device","device-to-host","host-to-array",
            "array-to-host","array-to-array","array-to-device","device-to-array","device-to-device","host-to-host","peer-to-peer"};
        row << ",\"kind\":\"gpu.activity\",\"scope\":\"copy\",\"name\":\"memcpy\",\"memory_event\":\"copy\""
            << ",\"direction\":" << quote(r.copyKind <= 10 ? directions[r.copyKind] : "unknown")
            << ",\"source_memory\":" << unsigned(r.srcKind) << ",\"destination_memory\":" << unsigned(r.dstKind)
            << ",\"runtime_correlation\":" << r.runtimeCorrelationId << ",\"transfer_bytes\":" << r.bytes;
        execution(row,r.deviceId,r.contextId,r.streamId,r.correlationId,r.graphId,r.graphNodeId);
        interval(row,r.start,r.end);
        break;
    }
    case CUPTI_ACTIVITY_KIND_MEMORY2: {
        auto& r = *reinterpret_cast<const CUpti_ActivityMemory4*>(record);
        auto operation = r.memoryOperationType == CUPTI_ACTIVITY_MEMORY_OPERATION_TYPE_ALLOCATION ? "allocation" :
            r.memoryOperationType == CUPTI_ACTIVITY_MEMORY_OPERATION_TYPE_RELEASE ? "release" : "unknown";
        row << ",\"kind\":\"gpu.resource\",\"name\":\"memory\",\"scope\":\"allocation\",\"memory_event\":" << quote(operation)
            << ",\"resource\":" << r.address << ",\"allocation_bytes\":" << r.bytes << ",\"memory_kind\":" << r.memoryKind
            << ",\"native_pid\":" << r.processId << ",\"source_ns\":" << r.timestamp;
        execution(row,r.deviceId,r.contextId,r.streamId,r.correlationId,0,0);
        break;
    }
    case CUPTI_ACTIVITY_KIND_CUDA_EVENT: {
        auto& r = *reinterpret_cast<const CUpti_ActivityCudaEvent2*>(record);
        row << ",\"kind\":\"gpu.activity\",\"scope\":\"event\",\"name\":\"CUDA event\",\"cuda_event\":" << r.eventId
            << ",\"event_sync_id\":" << r.cudaEventSyncId;
        if (r.deviceTimestamp) row << ",\"device_timestamp\":" << r.deviceTimestamp;
        execution(row,r.deviceId,r.contextId,r.streamId,r.correlationId,0,0);
        break;
    }
    case CUPTI_ACTIVITY_KIND_SYNCHRONIZATION: {
        auto& r = *reinterpret_cast<const CUpti_ActivitySynchronization2*>(record);
        row << ",\"kind\":\"gpu.activity\",\"name\":\"synchronization\",\"scope\":"
            << (r.type == CUPTI_ACTIVITY_SYNCHRONIZATION_TYPE_STREAM_WAIT_EVENT ? "\"stream wait\"" : "\"host synchronization\"")
            << ",\"sync_type\":" << r.type << ",\"cuda_event\":" << r.cudaEventId << ",\"event_sync_id\":" << r.cudaEventSyncId
            << ",\"context\":" << r.contextId << ",\"stream\":" << r.streamId
            << ",\"correlation\":" << r.correlationId << ",\"api_result\":" << r.returnValue;
        interval(row,r.start,r.end);
        break;
    }
    case CUPTI_ACTIVITY_KIND_UNIFIED_MEMORY_COUNTER: {
        auto& r = *reinterpret_cast<const CUpti_ActivityUnifiedMemoryCounter3*>(record);
        row << ",\"kind\":\"gpu.activity\",\"name\":\"unified memory\",\"scope\":\"managed memory\""
            << ",\"memory_event\":\"migration\",\"counter_kind\":" << r.counterKind
            << ",\"native_pid\":" << r.processId << ",\"source_memory\":" << r.srcId
            << ",\"destination_memory\":" << r.dstId << ",\"resource\":" << r.address
            << ",\"flags\":" << r.flags << ",\"raw\":" << r.value;
        if (r.counterKind == CUPTI_ACTIVITY_UNIFIED_MEMORY_COUNTER_KIND_BYTES_TRANSFER_HTOD ||
            r.counterKind == CUPTI_ACTIVITY_UNIFIED_MEMORY_COUNTER_KIND_BYTES_TRANSFER_DTOH ||
            r.counterKind == CUPTI_ACTIVITY_UNIFIED_MEMORY_COUNTER_KIND_BYTES_TRANSFER_DTOD)
            row << ",\"transfer_bytes\":" << r.value;
        interval(row,r.start,r.end);
        break;
    }
    default: return;
    }
    write(row.str());
}

inline void CUPTIAPI request(uint8_t** buffer, size_t* size, size_t* records) {
    *size = 1024 * 1024;
    *records = 0;
    *buffer = static_cast<uint8_t*>(std::malloc(*size));
    if (!*buffer) { *size = 0; ++loss; }
}

inline void CUPTIAPI receive(CUcontext context, uint32_t id, uint8_t* buffer, size_t, size_t valid) {
    try {
        CUpti_Activity* record = nullptr;
        CUptiResult status;
        while ((status = cuptiActivityGetNextRecord(buffer,valid,&record)) == CUPTI_SUCCESS)
            activity(record);
        if (status != CUPTI_ERROR_MAX_LIMIT_REACHED) ++loss;
        size_t dropped = 0;
        CUPTI(cuptiActivityGetNumDroppedRecords(context,id,&dropped));
        loss += dropped;
    } catch (...) { ++loss; }
    std::free(buffer);
}

inline void CUPTIAPI cloned(void*, CUpti_CallbackDomain domain, CUpti_CallbackId id, const void* data) {
    if (domain != CUPTI_CB_DOMAIN_RESOURCE || id != CUPTI_CBID_RESOURCE_GRAPHNODE_CLONED) return;
    try {
        auto* resource = static_cast<const CUpti_ResourceData*>(data);
        auto* graph = static_cast<const CUpti_GraphData*>(resource->resourceDescriptor);
        uint64_t original, clone;
        CUPTI(cuptiGetGraphNodeId(graph->originalNode,&original));
        CUPTI(cuptiGetGraphNodeId(graph->node,&clone));
        write("\"kind\":\"gpu.activity\",\"scope\":\"graph node\",\"name\":\"node cloned\",\"node\":" +
            std::to_string(clone) + ",\"original_node\":" + std::to_string(original));
    } catch (...) { ++loss; }
}

inline void open(const char* path) {
    stream.open(path,std::ios::app);
    if (!stream) throw std::runtime_error("invalid GPU output");
    CUpti_SubscriberHandle owner;
    auto result = cuptiSubscribe(&owner,cloned,nullptr);
    if (result == CUPTI_ERROR_MULTIPLE_SUBSCRIBERS_NOT_SUPPORTED)
        throw std::runtime_error("another CUPTI subscriber is active");
    if (result != CUPTI_SUCCESS)
        throw std::runtime_error("CUPTI subscriber unavailable: " + std::to_string(result));
    subscriber = owner;
    uint32_t version;
    CUPTI(cuptiGetVersion(&version));
    if (version != CUPTI_API_VERSION || version != 28) throw std::runtime_error("requires matching CUPTI 12.9");
    CUPTI(cuptiEnableCallback(1,subscriber,CUPTI_CB_DOMAIN_RESOURCE,CUPTI_CBID_RESOURCE_GRAPHNODE_CLONED));
    CUPTI(cuptiActivityRegisterCallbacks(request,receive));
    registered = true;
    auto latency = cuptiActivityEnableLatencyTimestamps(1);
    write("\"kind\":\"event\",\"name\":\"cupti_version\",\"api\":" + std::to_string(version)
        + ",\"subscriber_acquired\":true,\"latency_access_result\":" + std::to_string(latency));
    auto kinds = {CUPTI_ACTIVITY_KIND_DEVICE,CUPTI_ACTIVITY_KIND_CONTEXT,
                      CUPTI_ACTIVITY_KIND_RUNTIME,CUPTI_ACTIVITY_KIND_DRIVER,CUPTI_ACTIVITY_KIND_EXTERNAL_CORRELATION,
                      CUPTI_ACTIVITY_KIND_CONCURRENT_KERNEL,CUPTI_ACTIVITY_KIND_MEMCPY,CUPTI_ACTIVITY_KIND_MEMORY2,
                      CUPTI_ACTIVITY_KIND_CUDA_EVENT,CUPTI_ACTIVITY_KIND_SYNCHRONIZATION};
    enabled.reserve(kinds.size()+1); // Include optional managed-memory tracing.
    for (auto kind : kinds) {
        CUPTI(cuptiActivityEnable(kind));
        enabled.push_back(kind);
    }
    CUpti_ActivityUnifiedMemoryCounterConfig counters[2]{};
    counters[0].kind = CUPTI_ACTIVITY_UNIFIED_MEMORY_COUNTER_KIND_BYTES_TRANSFER_HTOD;
    counters[1].kind = CUPTI_ACTIVITY_UNIFIED_MEMORY_COUNTER_KIND_BYTES_TRANSFER_DTOH;
    counters[0].enable = counters[1].enable = 1;
    auto status = cuptiActivityConfigureUnifiedMemoryCounter(counters,2);
    if (status == CUPTI_SUCCESS) status = cuptiActivityEnable(CUPTI_ACTIVITY_KIND_UNIFIED_MEMORY_COUNTER);
    if (status == CUPTI_SUCCESS) enabled.push_back(CUPTI_ACTIVITY_KIND_UNIFIED_MEMORY_COUNTER);
    write("\"kind\":\"event\",\"name\":\"managed_copy_access\",\"result\":" + std::to_string(status));
}

// Never touch a foreign subscriber. An optional setup failure is recoverable
// only if all of the activity kinds we enabled can be shut down.
inline void disable() {
    if (!subscriber) return;
    while (!enabled.empty()) {
        CUPTI(cuptiActivityDisable(enabled.back()));
        enabled.pop_back();
    }
    if (registered) CUPTI(cuptiActivityFlushAll(0));
    CUPTI(cuptiUnsubscribe(subscriber));
    subscriber = nullptr;
}

inline void finish(bool last, const std::string& checks) {
    CUPTI(cuptiActivityFlushAll(0));
    if (last) disable();
    auto dropped = loss.exchange(0);
    write("\"kind\":\"event\",\"name\":\"gpu_pass_end\",\"complete\":true,\"dropped\":" +
          std::to_string(dropped) + "," + checks);
    std::lock_guard<std::mutex> guard(lock);
    ++pass;
    if (last) stream.close();
}
}
