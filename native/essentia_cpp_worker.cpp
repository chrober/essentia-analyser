// Persistent, strictly single-threaded Essentia C++ DSP child.
// Compile against the original MTG/essentia library (no essentia-rs).
// All stdout bytes implement EFW1/REQ1/RES1; diagnostic text goes to stderr.
#include <essentia.h>
#include <algorithmfactory.h>
#include <algorithm.h>
#include <types.h>
#include "patch_stream_ring.h"
#include <streamingalgorithm.h>
#include <network.h>
#include <functional>

#include <algorithm>
#include <cstring>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <limits>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif

namespace {
constexpr std::uint32_t kMaxPath = 16384;
constexpr std::uint32_t kMaxPatches = 2048;
constexpr std::size_t kFrame = 512;
constexpr std::size_t kHop = 256;
constexpr std::size_t kBands = 96;
constexpr std::size_t kPatchFrames = 128;
constexpr std::size_t kPatchHop = 62;
constexpr std::size_t kMaxError = 4096;
using Clock = std::chrono::steady_clock;

void write_u32(std::uint32_t value) {
    for (unsigned n = 0; n != 4; ++n) std::cout.put(char(value >> (8 * n)));
}
void write_u64(std::uint64_t value) {
    for (unsigned n = 0; n != 8; ++n) std::cout.put(char(value >> (8 * n)));
}
std::uint32_t read_u32() {
    char bytes[4];
    if (!std::cin.read(bytes, 4)) throw std::runtime_error("truncated request integer");
    std::uint32_t value = 0;
    for (unsigned n = 0; n != 4; ++n)
        value |= std::uint32_t(static_cast<unsigned char>(bytes[n])) << (8 * n);
    return value;
}
void write_f32(float value) {
    static_assert(sizeof(float) == 4, "IEEE-754 binary32 is required");
    std::uint32_t bits = 0;
    std::memcpy(&bits, &value, sizeof(bits));
    write_u32(bits);
}
std::uint64_t elapsed_ns(Clock::time_point since) {
    return std::uint64_t(std::chrono::duration_cast<
        std::chrono::nanoseconds>(Clock::now() - since).count());
}
void header(unsigned char status, std::uint32_t count,
            std::uint64_t decode_ns, std::uint64_t features_ns) {
    std::cout.write("RES1", 4);
    std::cout.put(char(status));
    write_u32(count);
    write_u64(decode_ns);
    write_u64(features_ns);
}
void error_reply(std::string message) {
    if (message.size() > kMaxError) message.resize(kMaxError);
    header(1, std::uint32_t(message.size()), 0, 0);
    std::cout.write(message.data(), std::streamsize(message.size()));
    std::cout.flush();
}
struct Patches {
    std::vector<std::vector<essentia::Real>> bands;
    std::size_t count;
    std::uint64_t decode_ns;
    std::uint64_t features_ns;
};

Patches analyze(const std::string& path, std::uint32_t limit) {
    using essentia::Real;
    using essentia::standard::Algorithm;
    const auto started = Clock::now();
    auto& factory = essentia::standard::AlgorithmFactory::instance();

    std::unique_ptr<Algorithm> loader(factory.create(
        "MonoLoader", "filename", path, "sampleRate", Real(16000),
        "downmix", "mix", "resampleQuality", 4));
    std::vector<Real> audio;
    loader->output("audio").set(audio);
    loader->compute();
    const auto decode_ns = elapsed_ns(started);
    if (audio.empty()) throw std::runtime_error("empty decoded audio");
    if (audio.size() < kFrame) throw std::runtime_error("audio too short");

    // The original Essentia FrameCutter controls centered zero-padding.
    std::unique_ptr<Algorithm> cutter(factory.create(
        "FrameCutter", "frameSize", int(kFrame), "hopSize", int(kHop),
        "startFromZero", false, "validFrameThresholdRatio", Real(0)));
    std::unique_ptr<Algorithm> tim(factory.create("TensorflowInputMusiCNN"));
    std::vector<Real> frame, bands;
    cutter->input("signal").set(audio);
    cutter->output("frame").set(frame);
    tim->input("frame").set(frame);
    tim->output("bands").set(bands);

    Patches result;
    result.decode_ns = decode_ns;
    result.features_ns = 0;
    // No extra FFT/filter bank code: this is the original Essentia pipeline.
    // Reference TensorflowPredictEffnetDiscogs uses ceil(samples / hop)
    // frames. Stand-alone FrameCutter may return one additional final frame.
    const auto expected_frames = (audio.size() + kHop - 1) / kHop;
    while (result.bands.size() < expected_frames) {
        cutter->compute();
        if (frame.empty()) break;
        tim->compute();
        if (bands.size() != kBands) throw std::runtime_error("unexpected Essentia mel bands");
        for (Real v : bands) {
            if (!std::isfinite(v) || v < 0) throw std::runtime_error("invalid mel coefficient");
        }
        result.bands.push_back(bands);
    }
    const auto frames = result.bands.size();
    if (frames < kPatchFrames) throw std::runtime_error("audio too short for EffNet patch");
    const auto available = 1 + (frames - kPatchFrames) / kPatchHop;
    // A missing user patch cap is NOT permission to silently truncate a song.
    if (available > kMaxPatches && limit == 0)
        throw std::runtime_error("song exceeds native IPC patch cap; specify a smaller explicit max-patches");
    result.count = limit == 0 ? available : std::min<std::size_t>(available, limit);
    if (result.count == 0 || result.count > kMaxPatches)
        throw std::runtime_error("invalid native patch count");
    result.features_ns = elapsed_ns(started) - decode_ns;
    return result;
}
void success_reply(const Patches& p) {
    header(0, std::uint32_t(p.count), p.decode_ns, p.features_ns);
    for (std::size_t n = 0; n < p.count; ++n) {
        const auto begin = n * kPatchHop;
        for (std::size_t i = 0; i < kPatchFrames; ++i) {
            for (auto value : p.bands[begin + i]) write_f32(float(value));
        }
    }
    std::cout.flush();
}
// EFW2 is opt-in. PCM remains whole-track MonoLoader output in stage 1.
// Emit each complete patch in order; a late failure aborts all results.
void stream_analyze(const std::string& path, std::uint32_t limit) {
    using essentia::Real;
    using essentia::standard::Algorithm;
    using namespace essentia_patch_stream;
    const auto started = Clock::now();
    auto& factory = essentia::standard::AlgorithmFactory::instance();
    std::unique_ptr<Algorithm> loader(factory.create(
        "MonoLoader", "filename", path, "sampleRate", Real(16000),
        "downmix", "mix", "resampleQuality", 4));
    std::vector<Real> audio;
    loader->output("audio").set(audio);
    loader->compute();
    const auto decode_ns = elapsed_ns(started);
    if (audio.empty()) throw std::runtime_error("empty decoded audio");
    if (audio.size() < kFrame) throw std::runtime_error("audio too short");
    std::unique_ptr<Algorithm> cutter(factory.create(
        "FrameCutter", "frameSize", int(kFrame), "hopSize", int(kHop),
        "startFromZero", false, "validFrameThresholdRatio", Real(0)));
    std::unique_ptr<Algorithm> tim(factory.create("TensorflowInputMusiCNN"));
    std::vector<Real> frame, row;
    cutter->input("signal").set(audio);
    cutter->output("frame").set(frame);
    tim->input("frame").set(frame);
    tim->output("bands").set(row);
    Ring ring(limit);
    std::array<char,frames*bands*4> wire{};
    std::uint64_t write_ns = 0;
    const auto expected = audio.size()/kHop + (audio.size()%kHop != 0);
    for (std::size_t n=0;n<expected;++n) {
        cutter->compute();
        if (frame.empty()) break;
        tim->compute();
        ring.push(row,[&](const auto& data,std::size_t head) {
            std::size_t pos=0;
            for (std::size_t i=0;i<frames;++i) {
                for (float v : data[(head+i)%frames]) {
                    std::uint32_t bits=0;
                    std::memcpy(&bits,&v,4);
                    for (unsigned j=0;j<4;++j) wire[pos++]=char(bits>>(8*j));
                }
            }
            const auto sent=Clock::now();
            std::cout.write("PAT2",4);
            std::cout.write(wire.data(),std::streamsize(wire.size()));
            std::cout.flush();
            if (!std::cout) throw std::runtime_error("parent pipe closed");
            write_ns += elapsed_ns(sent);
        });
    }
    if (!ring.count()) throw std::runtime_error("audio too short for EffNet patch");
    const auto total_ns = elapsed_ns(started);
    std::cout.write("END2",4);
    write_u32(ring.count());
    write_u64(decode_ns);
    write_u64(total_ns - decode_ns - write_ns);
    std::cout.flush();
}
// Experimental PCM streaming path. Native CLI only until actual DSP parity
// and memory gates pass. Keep the last frame pending until the decoded
// sample count is known; the legacy frontend limits frames to ceil(N/256).
class StreamingFrameConsumer final : public essentia::streaming::Algorithm {
    essentia::streaming::Sink<std::vector<essentia::Real>> input_;
    std::vector<essentia::Real> pending_;
    std::function<void(const std::vector<essentia::Real>&)> consume_;
    std::uint64_t received_ = 0;
public:
    explicit StreamingFrameConsumer(
        std::function<void(const std::vector<essentia::Real>&)> consume)
        : consume_(std::move(consume)) {
        setName("StreamingFrameConsumer");
        declareInput(input_,1,"frame","bounded frame consumer");
    }
    void declareParameters() override {}
    essentia::streaming::AlgorithmStatus process() override {
        using namespace essentia::streaming;
        if (!input_.acquire(1)) return NO_INPUT;
        const auto& frame = input_.firstToken();
        if (frame.size() != kFrame) throw std::runtime_error("invalid streaming frame size");
        if (received_) consume_(pending_);
        pending_ = frame;
        ++received_;
        input_.release(1);
        return OK;
    }
    void finish(std::uint64_t samples) {
        if (samples < kFrame) throw std::runtime_error("audio too short");
        const auto expected = samples/kHop + (samples%kHop != 0);
        if (received_ == expected) consume_(pending_);
        else if (received_ != expected+1)
            throw std::runtime_error("streaming FrameCutter count differs from legacy contract");
        // Exactly one optional trailing frame has its center >= end of
        // signal; do not include it in the legacy ceil(N/hop) sequence.
    }
};

void stream_audio_analyze(const std::string& path, std::uint32_t limit) {
    using essentia::Real;
    using namespace essentia_patch_stream;
    using namespace essentia::streaming;
    const auto started = Clock::now();
    auto& factory = AlgorithmFactory::instance();
    // Original streaming MonoLoader is exactly the inner network used by
    // standard MonoLoader, but without its collecting VectorOutput.
    std::unique_ptr<Algorithm> loader(factory.create(
        "MonoLoader","filename",path,"sampleRate",Real(16000),
        "downmix","mix","resampleQuality",4));
    std::unique_ptr<Algorithm> cutter(factory.create(
        "FrameCutter","frameSize",int(kFrame),"hopSize",int(kHop),
        "startFromZero",false,"validFrameThresholdRatio",Real(0),
        "silentFrames","keep"));
    std::unique_ptr<essentia::standard::Algorithm> tim(
        essentia::standard::AlgorithmFactory::create("TensorflowInputMusiCNN"));
    std::vector<Real> frame,row;
    tim->input("frame").set(frame);
    tim->output("bands").set(row);
    Ring ring(limit);
    std::array<char,frames*bands*4> wire{};
    std::uint64_t write_ns=0, mel_ns=0;
    StreamingFrameConsumer sink([&](const std::vector<Real>& next) {
        auto at=Clock::now();
        frame=next;
        tim->compute();
        ring.push(row,[&](const auto& data,std::size_t head) {
            std::size_t pos=0;
            for (std::size_t i=0;i<frames;++i) {
                for (float v : data[(head+i)%frames]) {
                    std::uint32_t bits=0;
                    std::memcpy(&bits,&v,4);
                    for (unsigned j=0;j<4;++j) wire[pos++]=char(bits>>(8*j));
                }
            }
            const auto sent=Clock::now();
            std::cout.write("PAT2",4);
            std::cout.write(wire.data(),std::streamsize(wire.size()));
            std::cout.flush();
            if (!std::cout) throw std::runtime_error("parent pipe closed");
            write_ns+=elapsed_ns(sent);
        });
        mel_ns+=elapsed_ns(at);
    });
    connect(loader->output("audio"),cutter->input("signal"));
    connect(cutter->output("frame"),sink.input("frame"));
    essentia::scheduler::Network network(loader.get(),false);
    // Upstream source/FrameCutter counters are signed int. Keep a wide
    // margin below overflow in both input-rate and output-rate domains.
    const auto original_rate=loader->parameter("originalSampleRate").toReal();
    if (!std::isfinite(original_rate) || original_rate<1 || original_rate>384000)
        throw std::runtime_error("unsupported original sample rate for streaming prototype");
    const auto sample_bound=std::min<std::uint64_t>(1000000000ULL,
        std::uint64_t(1000000000.0*16000.0/original_rate));
    network.runPrepare();
    int samples=0;
    bool more=true;
    do {
        more=network.runStep();
        const int next=loader->output("audio").totalProduced();
        if (next<samples || std::uint64_t(next)>sample_bound)
            throw std::runtime_error("audio exceeds prototype native sample-counter safety bound");
        samples=next;
    } while (more);
    sink.finish(std::uint64_t(samples));
    if (!ring.count()) throw std::runtime_error("audio too short for EffNet patch");
    const auto total=elapsed_ns(started);
    // Scheduler, decode and resample time is the residual, not an isolated
    // decoder measurement. Native feature callback and pipe timings overlap.
    std::cout.write("END2",4);
    write_u32(ring.count());
    write_u64(total>=mel_ns?total-mel_ns:0);
    write_u64(mel_ns>=write_ns?mel_ns-write_ns:0);
    std::cout.flush();
}

void stream_error(std::string message) {
    if (message.size()>kMaxError) message.resize(kMaxError);
    std::cout.write("ERR2",4);
    write_u32(std::uint32_t(message.size()));
    std::cout.write(message.data(),std::streamsize(message.size()));
    std::cout.flush();
}
void run(bool streaming, bool audio_streaming) {
    while (true) {
        char magic[4];
        std::cin.read(magic, 4);
        if (std::cin.gcount() == 0 && std::cin.eof()) break;
        if (!std::cin || std::string(magic, 4) != (streaming ? "REQ2" : "REQ1")) {
            throw std::runtime_error("invalid native request magic");
        }
        const auto path_size = read_u32();
        const auto patch_cap = read_u32();
        if (!path_size || path_size > kMaxPath || patch_cap > (streaming ? essentia_patch_stream::max_patches : kMaxPatches)) {
            throw std::runtime_error("request outside fixed IPC bounds");
        }
        std::string path(path_size, '\0');
        if (!std::cin.read(&path[0], std::streamsize(path_size)))
            throw std::runtime_error("truncated native path");
        if (path.find('\0') != std::string::npos)
            throw std::runtime_error("invalid NUL in audio path");
        try {
            if (audio_streaming) stream_audio_analyze(path,patch_cap);
            else if (streaming) stream_analyze(path,patch_cap);
            else success_reply(analyze(path, patch_cap));
        } catch (const std::exception& e) {
            if (streaming) stream_error(e.what());
            else error_reply(e.what());
        }
        if (!std::cout) throw std::runtime_error("parent pipe closed");
    }
}
} // namespace

int main(int argc,char** argv) {
    try {
#ifdef _WIN32
        // Windows CRT text mode may convert LF bytes inside binary f32
        // Mel patches to CRLF and reinterpret 0x1A on stdin as EOF.
        // Both pipes MUST be byte-exact before any EFW1/REQ1/RES1 traffic.
        if (_setmode(_fileno(stdin), _O_BINARY) == -1 ||
            _setmode(_fileno(stdout), _O_BINARY) == -1) {
            throw std::runtime_error("failed to set native Essentia IPC pipe binary mode");
        }
#endif
        const bool audio_streaming = argc == 2 && std::string(argv[1]) == "--stream-audio";
        const bool streaming = audio_streaming || (argc == 2 && std::string(argv[1]) == "--stream-patches");
        if (argc != 1 && !streaming) throw std::runtime_error("unknown worker arguments");
        essentia::init();
        // Handshake only after original Essentia has initialized.
        std::cout.write(streaming ? "EFW2" : "EFW1", 4);
        std::cout.flush();
        run(streaming,audio_streaming);
        essentia::shutdown();
        return 0;
    } catch (const std::exception& e) {
        std::cerr << "essentia-cpp-worker fatal: " << e.what() << "\n";
        return 1;
    }
}
