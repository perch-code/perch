// Encodes the RGBA stream from render.mjs. We only need one second of
// lookahead to tell a passing transition from text that stays on screen.
#include <webp/demux.h>
#include <webp/encode.h>
#include <webp/mux.h>

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <deque>
#include <fstream>
#include <future>
#include <iostream>
#include <stdexcept>
#include <string>
#include <vector>

namespace {
constexpr int tile = 16; // VP8 macroblock
int width, height, cols, rows, fps, motion_quality;

void check(bool ok, const char* message) {
    if (!ok) throw std::runtime_error(message);
}

struct Frame {
    std::vector<uint32_t> pixels = std::vector<uint32_t>(width * height);
    std::vector<bool> changed = std::vector<bool>(cols * rows);
    int left = width, top = height, right = 0, bottom = 0, blocks = 0;
    bool key;

    void read(bool refresh, const Frame* previous) {
        key = refresh;
        check(bool(std::cin.read(reinterpret_cast<char*>(pixels.data()), pixels.size() * 4)),
              "Incomplete RGBA frame");
        for (int y = 0; y < height; y += tile) {
            for (int x = 0; x < width; x += tile) {
                bool dirty = key;
                const int end = std::min(y + tile, height);
                for (int k = y; k < end && !dirty; ++k) {
                    const int p = k * width + x;
                    dirty = std::memcmp(&pixels[p], &previous->pixels[p], tile * 4) != 0;
                }
                if (!dirty) continue;
                changed[(y / tile) * cols + x / tile] = true;
                ++blocks;
                left = std::min(left, x);
                right = std::max(right, x + tile);
                top = std::min(top, y);
                bottom = end;
            }
        }
    }

    // For sparse changes (e.g. cursor and code highlight), keep the old
    // pixels between them. Preserve RGB just inside transparent edges to
    // avoid dark fringes when the encoder subsamples the chroma.
    void mask_gaps() {
        auto dirty = [&](int x, int y) {
            return changed[std::clamp(y, 0, rows-1) * cols + std::clamp(x, 0, cols-1)];
        };
        for (int y = top; y < bottom; ++y) {
            for (int x = left; x < right; ++x) {
                const int bx = x / tile, by = y / tile;
                if (dirty(bx, by)) continue;
                const int dx = (x % tile + 4) / 8 - 1, dy = (y % tile + 4) / 8 - 1;
                const bool edge = dirty(bx + dx, by) || dirty(bx, by + dy) || dirty(bx + dx, by + dy);
                auto& pixel = pixels[y * width + x];
                if (edge) reinterpret_cast<uint8_t*>(&pixel)[3] = 0;
                else pixel = 0;
            }
        }
    }
};

int quality(const std::deque<Frame>& pending) {
    const Frame& frame = pending.front();
    if (frame.key) return 64;
    // Blend from motion quality to reading quality as changed tiles persist.
    double hold = 0;
    for (int b = 0; b < cols * rows; ++b) {
        if (!frame.changed[b]) continue;
        size_t age = 1;
        while (age < pending.size() && !pending[age].changed[b]) ++age;
        hold += double(age - 1) / fps;
    }
    const int area = frame.blocks * tile * tile;
    const int bonus = area > 100000 ? 0 : area > 40000 ? 4 : area > 14000 ? 10 : area > 4000 ? 15 : 22;
    const int base = motion_quality + bonus;
    return base + int(std::lround((66 - base) * (hold / frame.blocks)));
}

struct Encoded {
    int x, y;
    bool blend;
    std::vector<uint8_t> bytes;
};

Encoded encode(Frame frame, int q) {
    const int w = frame.right - frame.left, h = frame.bottom - frame.top;
    const bool blend = !frame.key && w * h > 24000 && frame.blocks * tile * tile < w * h * .69;
    if (blend) frame.mask_gaps();

    WebPConfig config;
    check(WebPConfigPreset(&config, WEBP_PRESET_DRAWING, float(q)), "Invalid WebP preset");
    config.method = 6;
    config.use_sharp_yuv = frame.key;
    config.sns_strength = 39;
    config.filter_strength = 20;
    config.filter_sharpness = 5;
    config.exact = 1;
    WebPPicture picture;
    check(WebPPictureInit(&picture), "Cannot initialize WebP encoder");
    picture.width = w;
    picture.height = h;
    picture.use_argb = 1;
    WebPMemoryWriter writer;
    WebPMemoryWriterInit(&writer);
    picture.writer = WebPMemoryWrite;
    picture.custom_ptr = &writer;
    const auto* start = reinterpret_cast<const uint8_t*>(&frame.pixels[frame.top * width + frame.left]);
    check(WebPPictureImportRGBA(&picture, start, width * 4), "Cannot import frame");
    check(WebPEncode(&config, &picture), "Cannot encode frame");
    Encoded result{frame.left, frame.top, blend, {writer.mem, writer.mem + writer.size}};
    WebPMemoryWriterClear(&writer);
    WebPPictureFree(&picture);
    return result;
}

std::vector<Encoded> compress(const std::vector<bool>& keys) {
    std::vector<Encoded> frames(keys.size());
    std::deque<Frame> pending;
    std::deque<std::future<void>> jobs;
    for (size_t i = 0; i < keys.size(); ++i) {
        while (pending.size() <= size_t(fps) && i + pending.size() < keys.size()) {
            size_t next = i + pending.size();
            const Frame* previous = pending.empty() ? nullptr : &pending.back();
            pending.emplace_back().read(keys[next], previous);
        }
        if (pending.front().blocks) {
            const int q = quality(pending);
            jobs.push_back(std::async(std::launch::async,
                [frame = std::move(pending.front()), &frames, i, q]() mutable {
                    frames[i] = encode(std::move(frame), q);
                }));
            if (jobs.size() == 8) {
                jobs.front().get();
                jobs.pop_front();
            }
        }
        pending.pop_front();
    }
    for (auto& job : jobs) job.get();
    return frames;
}

int timestamp(size_t i) { return int((1000 * i + fps / 2) / fps); }

void write_animation(const char* path, const std::vector<Encoded>& frames) {
    WebPMux* mux = WebPMuxNew();
    const WebPMuxAnimParams animation{0xff0c3992, 0}; // loop forever
    check(mux && WebPMuxSetCanvasSize(mux, width, height) == WEBP_MUX_OK &&
          WebPMuxSetAnimationParams(mux, &animation) == WEBP_MUX_OK, "Cannot initialize WebP mux");
    for (size_t i = 0; i < frames.size();) {
        const auto& frame = frames[i];
        size_t next = i + 1;
        while (next < frames.size() && frames[next].bytes.empty()) ++next;
        WebPMuxFrameInfo info{};
        info.bitstream = {frame.bytes.data(), frame.bytes.size()};
        info.duration = timestamp(next) - timestamp(i);
        info.x_offset = frame.x;
        info.y_offset = frame.y;
        info.id = WEBP_CHUNK_ANMF;
        info.dispose_method = WEBP_MUX_DISPOSE_NONE;
        info.blend_method = frame.blend ? WEBP_MUX_BLEND : WEBP_MUX_NO_BLEND;
        check(WebPMuxPushFrame(mux, &info, 0) == WEBP_MUX_OK, "Cannot add WebP frame");
        i = next;
    }
    WebPData data;
    check(WebPMuxAssemble(mux, &data) == WEBP_MUX_OK, "Cannot assemble animation");
    WebPMuxDelete(mux);

    // Decode the complete loop before replacing the README asset.
    auto* decoder = WebPAnimDecoderNew(&data, nullptr);
    WebPAnimInfo info;
    check(decoder && WebPAnimDecoderGetInfo(decoder, &info) && info.loop_count == 0 &&
          int(info.canvas_width) == width && int(info.canvas_height) == height, "Invalid WebP animation");
    int end = 0;
    uint8_t* pixels;
    while (WebPAnimDecoderHasMoreFrames(decoder)) {
        check(WebPAnimDecoderGetNext(decoder, &pixels, &end), "Cannot decode WebP frame");
    }
    check(end == timestamp(frames.size()), "Incorrect WebP duration");
    WebPAnimDecoderDelete(decoder);
    std::ofstream out(path, std::ios::binary);
    out.write(reinterpret_cast<const char*>(data.bytes), data.size);
    out.close();
    check(bool(out), "Cannot write animation");
    WebPDataClear(&data);
    std::cout << info.frame_count << " frames, " << end << " ms, " << width << " x " << height << '\n';
}
} // namespace

int main(int argc, char** argv) try {
    std::ios::sync_with_stdio(false);
    std::cin.tie(nullptr);
    check(argc >= 7, "Expected output, width, height, fps, frame count, quality and keyframes");
    width = std::stoi(argv[2]);
    height = std::stoi(argv[3]);
    fps = std::stoi(argv[4]);
    int count = std::stoi(argv[5]);
    motion_quality = std::stoi(argv[6]);
    check(width > 0 && width % tile == 0 && height > 0 && fps > 0 && count > 0, "Invalid canvas or timing");
    cols = width / tile;
    rows = (height + tile - 1) / tile;
    std::vector<bool> keys(count);
    keys[0] = true;
    for (int i = 7; i < argc; ++i) keys.at(std::stoi(argv[i])) = true;
    write_animation(argv[1], compress(keys));
} catch (const std::exception& error) {
    std::cerr << error.what() << '\n';
    return 1;
}
