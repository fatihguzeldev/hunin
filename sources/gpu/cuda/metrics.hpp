// CUPTI 12.9. Use the host scheduler before enabling any work. Never let the
// profiler choose how many times to execute an application or kernel.
#pragma once
#include <cupti.h>
#include <cupti_profiler_host.h>
#include <cupti_profiler_target.h>
#include <cupti_range_profiler.h>
#include <cupti_target.h>
#include <cmath>
#include <iomanip>
#include <iostream>
#include <sstream>
#include <stdexcept>
#include <string>
#include <vector>

inline void checked(CUptiResult result, const char* call) {
    if (result == CUPTI_SUCCESS) return;
    const char* reason = nullptr;
    cuptiGetResultString(result, &reason);
    throw std::runtime_error(std::string(call) + ": " + (reason ? reason : "unknown CUPTI error"));
}
#define CUPTI(call) checked(call, #call)
#define PARAM(name, type) CUpti_##type##_Params name{CUpti_##type##_Params_STRUCT_SIZE}

inline std::string quote(const char* text) {
    if (!text) return "null";
    std::ostringstream out;
    out << '"';
    for (unsigned char c : std::string(text)) {
        if (c < 32) out << "\\u00" << std::hex << std::setfill('0') << std::setw(2) << unsigned(c);
        else {
            if (c == '"' || c == '\\') out << '\\';
            out << c;
        }
    }
    return out.str() + '"';
}

inline std::string hexBytes(const uint8_t* data, size_t length) {
    static const char digits[] = "0123456789abcdef";
    std::string out;
    out.reserve(length * 2);
    for (size_t i = 0; i < length; ++i) {
        out += digits[data[i] >> 4];
        out += digits[data[i] & 15];
    }
    return out;
}

inline std::vector<std::string> split(const std::string& input, char delimiter) {
    std::istringstream stream(input);
    std::vector<std::string> names;
    for (std::string item; std::getline(stream, item, delimiter); ) names.push_back(item);
    return names;
}

class MetricGroup {
    CUpti_Profiler_Host_Object* host = nullptr;
    std::vector<std::string> names;
    std::vector<const char*> metrics;
    std::vector<uint8_t> config, data;
    CUpti_RangeProfiler_Object* profiler = nullptr;
public:
    MetricGroup(const char* chip, const uint8_t* availability = nullptr) {
        PARAM(init, Profiler_Host_Initialize);
        init.profilerType = CUPTI_PROFILER_TYPE_RANGE_PROFILER;
        init.pChipName = chip;
        init.pCounterAvailabilityImage = availability;
        CUPTI(cuptiProfilerHostInitialize(&init));
        host = init.pHostObject;
    }
    MetricGroup(const MetricGroup&) = delete;
    ~MetricGroup() {
        PARAM(done, Profiler_Host_Deinitialize);
        done.pHostObject = host;
        cuptiProfilerHostDeinitialize(&done);
    }

    void list() const {
        for (auto type : {CUPTI_METRIC_TYPE_COUNTER,CUPTI_METRIC_TYPE_RATIO,CUPTI_METRIC_TYPE_THROUGHPUT}) {
            PARAM(base, Profiler_Host_GetBaseMetrics);
            base.pHostObject = host;
            base.metricType = type;
            CUPTI(cuptiProfilerHostGetBaseMetrics(&base));
            for (size_t i = 0; i < base.numMetrics; ++i) {
                PARAM(sub, Profiler_Host_GetSubMetrics);
                sub.pHostObject = host;
                sub.metricType = type;
                std::string metric = base.ppMetricNames[i];
                metric += type == CUPTI_METRIC_TYPE_COUNTER ? ".sum" :
                    type == CUPTI_METRIC_TYPE_RATIO ? ".ratio" : ".avg.pct_of_peak_sustained_elapsed";
                sub.pMetricName = metric.c_str();
                CUPTI(cuptiProfilerHostGetSubMetrics(&sub));
                std::cout << "{\"base\":" << quote(base.ppMetricNames[i]) << ",\"submetrics\":[";
                for (size_t k = 0; k < sub.numOfSubmetrics; ++k)
                    std::cout << (k ? "," : "") << quote(sub.ppSubMetrics[k]);
                std::cout << "]}\n";
            }
        }
    }

    void select(const std::string& selection) {
        names = split(selection, ',');
        if (names.empty() || names.size() > 128 || selection.back() == ',')
            throw std::runtime_error("expected 1..128 metrics");
        metrics.clear();
        for (auto& metric : names) {
            if (metric.empty()) throw std::runtime_error("empty metric");
            metrics.push_back(metric.c_str());
        }
    }

    std::string definition(const char* metric) const {
        PARAM(properties, Profiler_Host_GetMetricProperties);
        properties.pHostObject = host;
        properties.pMetricName = metric;
        CUPTI(cuptiProfilerHostGetMetricProperties(&properties));
        std::ostringstream row;
        row << "\"name\":" << quote(metric)
            << ",\"definition\":" << quote(properties.pDescription)
            << ",\"unit\":" << quote(properties.pDimUnit)
            << ",\"hardware_unit\":" << quote(properties.pHwUnit)
            << ",\"metric_type\":" << properties.metricType
            << ",\"calculation\":\"opaque CUPTI evaluation\",\"additive\":false";
        return row.str();
    }

    void describe(const std::string& selection) {
        select(selection);
        for (auto metric : metrics) std::cout << '{' << definition(metric) << "}\n";
    }

    size_t schedule(const std::string& selection) {
        select(selection);
        PARAM(add, Profiler_Host_ConfigAddMetrics);
        add.pHostObject = host;
        add.ppMetricNames = metrics.data();
        add.numMetrics = metrics.size();
        CUPTI(cuptiProfilerHostConfigAddMetrics(&add));
        PARAM(size, Profiler_Host_GetConfigImageSize);
        size.pHostObject = host;
        CUPTI(cuptiProfilerHostGetConfigImageSize(&size));
        config.resize(size.configImageSize);
        PARAM(image, Profiler_Host_GetConfigImage);
        image.pHostObject = host;
        image.configImageSize = config.size();
        image.pConfigImage = config.data();
        CUPTI(cuptiProfilerHostGetConfigImage(&image));
        PARAM(passes, Profiler_Host_GetNumOfPasses);
        passes.configImageSize = config.size();
        passes.pConfigImage = config.data();
        CUPTI(cuptiProfilerHostGetNumOfPasses(&passes));
        return passes.numOfPasses;
    }

    void prepare(CUpti_RangeProfiler_Object* object) {
        profiler = object;
        PARAM(size, RangeProfiler_GetCounterDataSize);
        size.pRangeProfilerObject = profiler;
        size.pMetricNames = metrics.data();
        size.numMetrics = metrics.size();
        size.maxNumOfRanges = size.maxNumRangeTreeNodes = 1;
        CUPTI(cuptiRangeProfilerGetCounterDataSize(&size));
        data.resize(size.counterDataSize);
        PARAM(init, RangeProfiler_CounterDataImage_Initialize);
        init.pRangeProfilerObject = profiler;
        init.pCounterData = data.data();
        init.counterDataSize = data.size();
        CUPTI(cuptiRangeProfilerCounterDataImageInitialize(&init));
    }

    void configure() {
        PARAM(set, RangeProfiler_SetConfig);
        set.pRangeProfilerObject = profiler;
        set.pConfig = config.data();
        set.configSize = config.size();
        set.pCounterDataImage = data.data();
        set.counterDataImageSize = data.size();
        set.range = CUPTI_UserRange;
        set.replayMode = CUPTI_UserReplay;
        set.minNestingLevel = set.numNestingLevels = set.targetNestingLevel = 1;
        set.maxRangesPerPass = 1;
        CUPTI(cuptiRangeProfilerSetConfig(&set));
    }

    void begin(const char* range) {
        PARAM(start, RangeProfiler_Start);
        start.pRangeProfilerObject = profiler;
        CUPTI(cuptiRangeProfilerStart(&start));
        PARAM(push, RangeProfiler_PushRange);
        push.pRangeProfilerObject = profiler;
        push.pRangeName = range;
        CUPTI(cuptiRangeProfilerPushRange(&push));
    }

    void end() {
        PARAM(pop, RangeProfiler_PopRange);
        pop.pRangeProfilerObject = profiler;
        CUPTI(cuptiRangeProfilerPopRange(&pop));
        PARAM(stop, RangeProfiler_Stop);
        stop.pRangeProfilerObject = profiler;
        CUPTI(cuptiRangeProfilerStop(&stop));
        if (!stop.isAllPassSubmitted) throw std::runtime_error("incomplete pass, refusing extra work");
        PARAM(decode, RangeProfiler_DecodeData);
        decode.pRangeProfilerObject = profiler;
        CUPTI(cuptiRangeProfilerDecodeData(&decode));
        if (decode.numOfRangeDropped) throw std::runtime_error("CUPTI dropped ranges");
    }

    // Preserve the vendor image and the exact parameters used to evaluate it.
    template<class Emit> void report(const char* range, Emit emit) {
        emit("\"kind\":\"event\",\"name\":\"cupti_image\",\"config_hex\":\"" +
             hexBytes(config.data(),config.size()) + "\",\"counter_data_hex\":\"" +
             hexBytes(data.data(),data.size()) + "\"");
        evaluate(range,emit);
    }

    template<class Emit> void reopen(const std::string& selection, std::vector<uint8_t> image, Emit emit) {
        select(selection);
        data = std::move(image);
        evaluate("checked-graph-and-direct",emit);
    }

private:
    template<class Emit> void evaluate(const char* range, Emit emit) {
        PARAM(info, RangeProfiler_GetCounterDataInfo);
        info.pCounterDataImage = data.data();
        info.counterDataImageSize = data.size();
        CUPTI(cuptiRangeProfilerGetCounterDataInfo(&info));
        if (info.numTotalRanges != 1) throw std::runtime_error("unexpected CUPTI range count");
        PARAM(observed, RangeProfiler_CounterData_GetRangeInfo);
        observed.pCounterDataImage = data.data();
        observed.counterDataImageSize = data.size();
        observed.rangeDelimiter = "/";
        CUPTI(cuptiRangeProfilerCounterDataGetRangeInfo(&observed));
        if (!observed.rangeName || std::string(observed.rangeName) != range)
            throw std::runtime_error("unexpected CUPTI range identity");
        std::vector<double> values(metrics.size());
        PARAM(eval, Profiler_Host_EvaluateToGpuValues);
        eval.pHostObject = host;
        eval.pCounterDataImage = data.data();
        eval.counterDataImageSize = data.size();
        eval.ppMetricNames = metrics.data();
        eval.numMetrics = metrics.size();
        eval.pMetricValues = values.data();
        CUPTI(cuptiProfilerHostEvaluateToGpuValues(&eval));
        for (size_t i = 0; i < metrics.size(); ++i) {
            std::ostringstream row;
            row << "\"kind\":\"gpu.metric\"," << definition(metrics[i])
                << ",\"scope\":\"range\",\"range\":" << quote(range);
            if (std::isfinite(values[i])) row << ",\"value\":" << std::setprecision(17) << values[i];
            else row << ",\"value\":null,\"valid\":false,\"complete\":false,\"reason\":\"non-finite metric\"";
            emit(row.str());
        }
    }
};
