// Shared by the real native frontend and fixture-only tests. Bounded by
// one patch of Mel frames; emit in exactly legacy start/hop order.
#pragma once
#include <array>
#include <cstddef>
#include <cstdint>
#include <stdexcept>
#include <cmath>

namespace essentia_patch_stream {
constexpr std::size_t bands = 96, frames = 128, hop = 62;
constexpr std::uint32_t max_patches = 1000000; // safety ceiling; no silent truncation
class Ring {
    std::array<std::array<float,bands>,frames> data_{};
    std::size_t head_ = 0, used_ = 0;
    std::uint32_t count_ = 0, limit_;
public:
    explicit Ring(std::uint32_t cap) : limit_(cap) {
        if (cap > max_patches) throw std::runtime_error("invalid streaming patch cap");
    }
    std::uint32_t count() const { return count_; }
    template<class Row, class Emit>
    void push(const Row& row, Emit emit) {
        if (row.size() != bands) throw std::runtime_error("unexpected Essentia mel bands");
        // Even after explicit cap, validate remaining frames as EFW1 does.
        for (auto v : row) if (!std::isfinite(v) || v < 0)
            throw std::runtime_error("invalid mel coefficient");
        if (limit_ && count_ == limit_) return;
        auto& dst = data_[(head_ + used_) % frames];
        for (std::size_t i=0;i<bands;++i) dst[i] = float(row[i]);
        if (++used_ != frames) return;
        if (count_ == max_patches)
            throw std::runtime_error("song exceeds streaming safety ceiling");
        // Read ring in chronological order; callback owns no persistent data.
        emit(data_, head_);
        ++count_;
        head_ = (head_ + hop) % frames;
        used_ -= hop;
    }
};
}
