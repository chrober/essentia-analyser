// Test-only native worker: no Essentia, no audio, no ONNX.
// Reproduces the EFW1/REQ1/RES1 binary protocol for Rust integration tests.
#include <cstdint>
#include <chrono>
#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif
#include <thread>
#include <cstring>
#include <iostream>
#include <string>
#include "patch_stream_ring.h"
#include <array>
#include <limits>
#ifdef ESSENTIA_PE_FIXTURE_DEP
extern "C" __declspec(dllimport) int bliss_fixture_dependency();
#endif

static bool read_u32(std::uint32_t& x) {
    char b[4];
    if (!std::cin.read(b, 4)) return false;
    x = 0;
    for (int i = 0; i != 4; ++i)
        x |= std::uint32_t(static_cast<unsigned char>(b[i])) << (i * 8);
    return true;
}
static void write_u32(std::uint32_t x) {
    for (int i = 0; i != 4; ++i) std::cout.put(char(x >> (i * 8)));
}
static void write_u64(std::uint64_t x) {
    for (int i = 0; i != 8; ++i) std::cout.put(char(x >> (i * 8)));
}
static void header(std::uint8_t status, std::uint32_t count) {
    std::cout.write("RES1", 4);
    std::cout.put(char(status));
    write_u32(count);
    write_u64(1000000);
    write_u64(2000000);
}
// No actual audio or upstream Essentia: verify ring chronology against
// direct indexing across wrap, full-tail, explicit-cap and long-count cases.
static int test_ring() {
    using namespace essentia_patch_stream;
    for (std::size_t n : {std::size_t(127),std::size_t(128),std::size_t(189),std::size_t(190),std::size_t(751),std::size_t(127300)}) {
        for (std::uint32_t cap : {0u,1u,3u}) {
            Ring ring(cap);
            std::size_t emitted=0;
            for (std::size_t i=0;i<n;++i) {
                std::array<float,bands> row{};
                for (std::size_t b=0;b<bands;++b) row[b]=float(i*bands+b);
                ring.push(row,[&](const auto& data,std::size_t head) {
                    for (std::size_t j=0;j<frames;++j)
                        for (std::size_t b=0;b<bands;++b)
                            if (data[(head+j)%frames][b] != float((emitted*hop+j)*bands+b))
                                throw std::runtime_error("ring order mismatch");
                    ++emitted;
                });
            }
            auto expected=n<frames?0:1+(n-frames)/hop;
            if (cap && expected>cap) expected=cap;
            if (ring.count()!=expected || emitted!=expected) return 20;
        }
    }
    Ring capped(1);
    std::array<float,bands> row{};
    for (std::size_t i=0;i<frames;++i) capped.push(row,[](const auto&,auto){});
    row[0]=std::numeric_limits<float>::quiet_NaN();
    try { capped.push(row,[](const auto&,auto){}); }
    catch (const std::runtime_error&) { return 0; }
    return 21;
}
static void streaming_reply(const std::string& path,std::uint32_t cap) {
    std::uint32_t count=path.find("long")!=std::string::npos?2051u:3u;
    if (cap && count>cap) count=cap;
    std::array<char,128*96*4> payload{};
    for (std::size_t i=0;i<128*96;++i) {
        const float value=0.25f;
        std::uint32_t bits=0; std::memcpy(&bits,&value,4);
        for (unsigned j=0;j<4;++j) payload[i*4+j]=char(bits>>(8*j));
    }
    for (std::uint32_t i=0;i<count;++i) {
        std::cout.write("PAT2",4);
        std::cout.write(payload.data(),std::streamsize(payload.size()));
        std::cout.flush();
        if (!std::cout) return;
        if (path.find("late-error")!=std::string::npos) {
            const std::string msg="synthetic late failure";
            std::cout.write("ERR2",4); write_u32(std::uint32_t(msg.size()));
            std::cout.write(msg.data(),msg.size()); std::cout.flush(); return;
        }
        if (path.find("hang")!=std::string::npos) {
            std::this_thread::sleep_for(std::chrono::seconds(5)); return;
        }
    }
    if (path.find("missing-terminal")!=std::string::npos) return;
    std::cout.write("END2",4);
    write_u32(path.find("bad-count")!=std::string::npos?count+1:count);
    write_u64(1000000); write_u64(2000000);
    if (path.find("trailing")!=std::string::npos) std::cout.put('X');
    std::cout.flush();
}
int main(int argc,char** argv) {
#ifdef _WIN32
    if (_setmode(_fileno(stdin), _O_BINARY) == -1 ||
        _setmode(_fileno(stdout), _O_BINARY) == -1) return 12;
#endif
#ifdef ESSENTIA_PE_FIXTURE_DEP
    // Fail the handshake if the packaged native import DLL was not actually
    // linked and executed. The mock worker is NEVER an Essentia binary.
    if (bliss_fixture_dependency() != 0x1234) return 11;
#endif
    if (argc==2 && std::string(argv[1])=="--test-patch-ring") return test_ring();
    const bool pcm=argc==2 && std::string(argv[1])=="--stream-audio";
    const bool streaming=pcm || (argc==2 && std::string(argv[1])=="--stream-patches");
    if (argc!=1 && !streaming) return 22;
    std::cout.write(streaming ? "EFW2" : "EFW1", 4);
    std::cout.flush();
    while (true) {
        char magic[4];
        std::cin.read(magic, 4);
        if (std::cin.gcount() == 0 && std::cin.eof()) return 0;
        if (!std::cin || std::memcmp(magic, streaming ? "REQ2" : "REQ1", 4)) return 2;
        std::uint32_t len = 0, cap = 0;
        if (!read_u32(len) || !read_u32(cap) || len == 0 || len > 16384 || cap > (streaming ? essentia_patch_stream::max_patches : 2048u))
            return 3;
        std::string path(len, '\0');
        if (!std::cin.read(path.data(), len)) return 4;
        if (path.find("require-pcm")!=std::string::npos && !pcm) return 23;
        if (streaming) {
            streaming_reply(path,cap);
            if (path.find("crash")!=std::string::npos) return 9;
        } else if (path.find("container-open") != std::string::npos) {
            const std::string message = "AudioLoader: Could not open file fixture";
            header(1, std::uint32_t(message.size()));
            std::cout.write(message.data(), message.size());
            if (path.find("trailing") != std::string::npos) std::cout.put('X');
            if (path.find("abnormal") != std::string::npos) {
                std::cout.flush();
                return 9;
            }
        } else if (path.find("fail") != std::string::npos) {
            const std::string message = "test worker failure";
            header(1, std::uint32_t(message.size()));
            std::cout.write(message.data(), message.size());
        } else if (path.find("hang") != std::string::npos) {
            std::this_thread::sleep_for(std::chrono::seconds(5));
            continue;
        } else if (path.find("crash") != std::string::npos) {
            return 9;
        } else {
            header(0, 1);
            for (int i = 0; i != 128 * 96; ++i) {
                float f = 0.25f;
                std::uint32_t bits;
                std::memcpy(&bits, &f, sizeof(f));
                if (path.find("binary-bytes") != std::string::npos) {
                    // Little-endian includes CR, LF and CTRL-Z: reject text
                    // mode translations on Windows native pipes.
                    bits = 0x3f1a0a0d;
                }
                write_u32(bits);
            }
        }
        std::cout.flush();
        // Deliberately late stderr: it can arrive after the binary response.
        if (path.find("decode-warning") != std::string::npos) {
            std::cerr << "[mp3 @ fixture] original FFmpeg detail\n";
            std::cerr << "[ WARNING  ] AudioLoader: avcodec_send_packet error: Invalid data\n";
            std::cerr << "[ WARNING  ] AudioLoader: avcodec_receive_frame error: Invalid data\n";
            std::cerr.flush();
        }
    }
}
