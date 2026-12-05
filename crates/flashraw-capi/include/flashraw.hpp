// FlashRaw C++ API: a header-only C++17 RAII wrapper over the C API in flashraw.h.
//
//   #include <flashraw.hpp>
//
//   flashraw::file raw = flashraw::file::open("photo.NEF");
//   std::cout << raw.camera() << " " << raw.raw_width() << "x" << raw.raw_height() << "\n";
//
//   flashraw::decode_options opts;
//   opts.output = flashraw::output_format::rgba8;
//   flashraw::frame img = raw.decode(opts);
//   flashraw::span<const std::uint8_t> rgba = img.u8();
//
// Errors are reported as exceptions derived from flashraw::error (one class per error kind,
// e.g. flashraw::corrupt_file_error). Handles are move-only and released automatically.
// Thread safety follows the C API: a const flashraw::file may be decoded from several
// threads at once; frames are independent of each other and of their file.
//
// Documentation: docs/c-api.md. Licensed under MIT OR Apache-2.0.

#ifndef FLASHRAW_HPP
#define FLASHRAW_HPP

#include "flashraw.h"

#include <array>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <optional>
#include <stdexcept>
#include <string>
#include <type_traits>
#include <utility>
#include <vector>

namespace flashraw {

// ---------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------

/// Base class of every exception thrown by the wrapper.
class error : public std::runtime_error {
public:
    error(flashraw_status code, std::string kind, const std::string &message, std::string detail_json)
        : std::runtime_error(message), code_(code), kind_(std::move(kind)), detail_json_(std::move(detail_json)) {}

    /// The C status code (FLASHRAW_ERROR_*).
    flashraw_status code() const noexcept { return code_; }
    /// Kind name, e.g. "CorruptFile" (matches the Rust library's Error::kind()).
    const std::string &kind() const noexcept { return kind_; }
    /// Structured detail as JSON (e.g. the truncated strip), or an empty string.
    const std::string &detail_json() const noexcept { return detail_json_; }

private:
    flashraw_status code_;
    std::string kind_;
    std::string detail_json_;
};

#define FLASHRAW_HPP_ERROR(name)                                                                    \
    class name : public error {                                                                    \
    public:                                                                                        \
        using error::error;                                                                        \
    };
FLASHRAW_HPP_ERROR(unsupported_format_error)
FLASHRAW_HPP_ERROR(unsupported_compression_error)
FLASHRAW_HPP_ERROR(corrupt_file_error)
FLASHRAW_HPP_ERROR(invalid_metadata_error)
FLASHRAW_HPP_ERROR(camera_unsupported_error)
FLASHRAW_HPP_ERROR(gpu_unavailable_error)
/// The GPU was lost or hung during the decode; also caught as `gpu_unavailable_error`.
class gpu_device_lost_error : public gpu_unavailable_error {
public:
    using gpu_unavailable_error::gpu_unavailable_error;
};
FLASHRAW_HPP_ERROR(out_of_memory_error)
FLASHRAW_HPP_ERROR(limit_exceeded_error)
FLASHRAW_HPP_ERROR(not_available_error)
FLASHRAW_HPP_ERROR(invalid_argument_error)
FLASHRAW_HPP_ERROR(io_error)
FLASHRAW_HPP_ERROR(internal_error)
/// The decode was stopped by `cancel_token::cancel()`; nothing is wrong with the file.
FLASHRAW_HPP_ERROR(cancelled_error)
#undef FLASHRAW_HPP_ERROR

namespace detail {

inline std::string str(const char *p) { return p ? std::string(p) : std::string(); }

inline std::optional<std::string> opt_str(const char *p) {
    if (!p) return std::nullopt;
    return std::string(p);
}

/// Throw the exception matching `status`, using the thread's last error for details.
[[noreturn]] inline void throw_status(flashraw_status status) {
    std::string kind = str(flashraw_last_error_kind());
    std::string msg = str(flashraw_last_error_message());
    std::string detail = str(flashraw_last_error_detail_json());
    if (kind.empty()) kind = str(flashraw_error_kind_name(status));
    if (msg.empty()) msg = "flashraw: " + kind;
    switch (status) {
    case FLASHRAW_ERROR_UNSUPPORTED_FORMAT: throw unsupported_format_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_UNSUPPORTED_COMPRESSION: throw unsupported_compression_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_CORRUPT_FILE: throw corrupt_file_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_INVALID_METADATA: throw invalid_metadata_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_CAMERA_UNSUPPORTED: throw camera_unsupported_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_GPU_UNAVAILABLE: throw gpu_unavailable_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_GPU_DEVICE_LOST: throw gpu_device_lost_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_OUT_OF_MEMORY: throw out_of_memory_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_LIMIT_EXCEEDED: throw limit_exceeded_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_NOT_AVAILABLE: throw not_available_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_INVALID_ARGUMENT: throw invalid_argument_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_IO: throw io_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_INTERNAL: throw internal_error(status, kind, msg, detail);
    case FLASHRAW_ERROR_CANCELLED: throw cancelled_error(status, kind, msg, detail);
    default: throw error(status, kind, msg, detail);
    }
}

inline void check(flashraw_status status) {
    if (status != FLASHRAW_OK) throw_status(status);
}

/// Take ownership of a string returned by a *_json() function.
inline std::string take_string(char *p) {
    if (!p) throw_status(flashraw_last_error_code());
    std::string s(p);
    flashraw_string_free(p);
    return s;
}

} // namespace detail

// ---------------------------------------------------------------------------------------
// Small value types
// ---------------------------------------------------------------------------------------

/// A non-owning view of contiguous elements (a C++17 stand-in for std::span).
template <class T> class span {
public:
    using element_type = T;
    using value_type = std::remove_cv_t<T>;
    using size_type = std::size_t;
    using iterator = T *;

    constexpr span() noexcept = default;
    constexpr span(T *data, std::size_t size) noexcept : data_(data), size_(size) {}

    constexpr T *data() const noexcept { return data_; }
    constexpr std::size_t size() const noexcept { return size_; }
    constexpr std::size_t size_bytes() const noexcept { return size_ * sizeof(T); }
    constexpr bool empty() const noexcept { return size_ == 0; }
    constexpr T &operator[](std::size_t i) const noexcept { return data_[i]; }
    constexpr T *begin() const noexcept { return data_; }
    constexpr T *end() const noexcept { return data_ + size_; }
    /// Elements [offset, offset + count).
    constexpr span subspan(std::size_t offset, std::size_t count) const noexcept { return span(data_ + offset, count); }

private:
    T *data_ = nullptr;
    std::size_t size_ = 0;
};

enum class backend : std::int32_t {
    automatic = FLASHRAW_BACKEND_AUTO,
    cpu = FLASHRAW_BACKEND_CPU,
    cpu_simd = FLASHRAW_BACKEND_CPU_SIMD,
    gpu = FLASHRAW_BACKEND_GPU,
};

enum class output_format : std::int32_t {
    /// Not chosen: a decode with it fails.
    unspecified = FLASHRAW_OUTPUT_UNSPECIFIED,
    raw_u16 = FLASHRAW_OUTPUT_RAW_U16,
    raw_f32 = FLASHRAW_OUTPUT_RAW_F32,
    normalized_f32 = FLASHRAW_OUTPUT_NORMALIZED_F32,
    linear_rgb_f32 = FLASHRAW_OUTPUT_LINEAR_RGB_F32,
    rgba8 = FLASHRAW_OUTPUT_RGBA8,
    rgb16 = FLASHRAW_OUTPUT_RGB16,
    linear_rgb16 = FLASHRAW_OUTPUT_LINEAR_RGB16,
    linear_rgb_f16 = FLASHRAW_OUTPUT_LINEAR_RGB_F16,
};

enum class demosaic : std::int32_t {
    bilinear = FLASHRAW_DEMOSAIC_BILINEAR,
    half_size = FLASHRAW_DEMOSAIC_HALF_SIZE,
    edge_aware = FLASHRAW_DEMOSAIC_EDGE_AWARE,
    ahd = FLASHRAW_DEMOSAIC_AHD,
    auto_ = FLASHRAW_DEMOSAIC_AUTO,
    ppg = FLASHRAW_DEMOSAIC_PPG,
    rcd = FLASHRAW_DEMOSAIC_RCD,
};

enum class white_balance : std::int32_t {
    as_shot = FLASHRAW_WHITE_BALANCE_AS_SHOT,
    automatic = FLASHRAW_WHITE_BALANCE_AUTO,
    daylight = FLASHRAW_WHITE_BALANCE_DAYLIGHT,
};

enum class noise_reduction : std::int32_t {
    automatic = FLASHRAW_NOISE_REDUCTION_AUTO,
    off = FLASHRAW_NOISE_REDUCTION_OFF,
    low = FLASHRAW_NOISE_REDUCTION_LOW,
    medium = FLASHRAW_NOISE_REDUCTION_MEDIUM,
    high = FLASHRAW_NOISE_REDUCTION_HIGH,
};

enum class highlights : std::int32_t {
    clip = FLASHRAW_HIGHLIGHTS_CLIP,
    neutral = FLASHRAW_HIGHLIGHTS_NEUTRAL,
    blend = FLASHRAW_HIGHLIGHTS_BLEND,
    reconstruct = FLASHRAW_HIGHLIGHTS_RECONSTRUCT,
    /// The recommended handling, today clip.
    auto_ = FLASHRAW_HIGHLIGHTS_AUTO,
};

/// Tone of the display outputs (`flashraw_tone`).
enum class tone : std::int32_t {
    linear = FLASHRAW_TONE_LINEAR,
    standard = FLASHRAW_TONE_STANDARD,
    /// Standard for display outputs, none for linear ones.
    auto_ = FLASHRAW_TONE_AUTO,
};

/// Whether the camera's own lens correction settings count (`flashraw_lens_policy`).
enum class lens_policy : std::int32_t {
    on = FLASHRAW_LENS_POLICY_ON,
    camera = FLASHRAW_LENS_POLICY_CAMERA,
    off = FLASHRAW_LENS_POLICY_OFF,
};

/// Area returned after a geometric lens correction (`flashraw_lens_crop`).
enum class lens_crop : std::int32_t {
    preserve = FLASHRAW_LENS_CROP_PRESERVE,
    auto_ = FLASHRAW_LENS_CROP_AUTO,
    expand = FLASHRAW_LENS_CROP_EXPAND,
};

/// Resampling of a geometric lens correction (`flashraw_lens_resampling`).
enum class lens_resampling : std::int32_t {
    bicubic = FLASHRAW_LENS_RESAMPLING_BICUBIC,
    bilinear = FLASHRAW_LENS_RESAMPLING_BILINEAR,
    lanczos3 = FLASHRAW_LENS_RESAMPLING_LANCZOS3,
};

enum class corruption_policy : std::int32_t {
    recover = FLASHRAW_CORRUPTION_RECOVER,
    strict = FLASHRAW_CORRUPTION_STRICT,
};

enum class color_space : std::int32_t {
    srgb = FLASHRAW_COLOR_SPACE_SRGB,
    display_p3 = FLASHRAW_COLOR_SPACE_DISPLAY_P3,
    adobe_rgb = FLASHRAW_COLOR_SPACE_ADOBE_RGB,
    prophoto = FLASHRAW_COLOR_SPACE_PROPHOTO,
    rec2020 = FLASHRAW_COLOR_SPACE_REC2020,
    /// A frame converted to an output ICC profile (`frame::icc_profile()`).
    custom = FLASHRAW_COLOR_SPACE_CUSTOM,
};

enum class rendering_intent : std::int32_t {
    perceptual = FLASHRAW_INTENT_PERCEPTUAL,
    relative = FLASHRAW_INTENT_RELATIVE,
    saturation = FLASHRAW_INTENT_SATURATION,
    absolute = FLASHRAW_INTENT_ABSOLUTE,
};

enum class sample_type : std::int32_t {
    u8 = FLASHRAW_SAMPLE_U8,
    u16 = FLASHRAW_SAMPLE_U16,
    f32 = FLASHRAW_SAMPLE_F32,
    /// IEEE half floats as `std::uint16_t` bit patterns (`frame::f16_bits()`).
    f16 = FLASHRAW_SAMPLE_F16,
};

enum class sensor_layout : std::int32_t {
    bayer = FLASHRAW_LAYOUT_BAYER,
    xtrans = FLASHRAW_LAYOUT_XTRANS,
    quad_bayer = FLASHRAW_LAYOUT_QUAD_BAYER,
    other_cfa = FLASHRAW_LAYOUT_OTHER_CFA,
    monochrome = FLASHRAW_LAYOUT_MONOCHROME,
    linear = FLASHRAW_LAYOUT_LINEAR,
    foveon = FLASHRAW_LAYOUT_FOVEON,
    unknown = FLASHRAW_LAYOUT_UNKNOWN,
};

enum class matrix_kind : std::int32_t {
    color = FLASHRAW_MATRIX_COLOR,
    forward = FLASHRAW_MATRIX_FORWARD,
    calibration = FLASHRAW_MATRIX_CALIBRATION,
};

using rect = flashraw_rect;

/// A CFA pattern: `colors[y * width + x]` is a flashraw_cfa_color value.
struct cfa_pattern {
    std::uint32_t width = 0;
    std::uint32_t height = 0;
    std::vector<std::uint8_t> colors;

    /// Colour at sensor-buffer coordinates (the pattern repeats).
    std::uint8_t at(std::uint32_t x, std::uint32_t y) const { return colors[(y % height) * width + (x % width)]; }
    /// Pattern as letters, e.g. "RGGB".
    std::string letters() const {
        static const char names[] = "RGBCMYWE";
        std::string s;
        for (auto c : colors) s.push_back(c < 8 ? names[c] : '?');
        return s;
    }
};

/// Black level: `values[((y % rows) * cols + (x % cols)) * samples + (c % samples)]`.
struct black_level {
    std::uint32_t rows = 1;
    std::uint32_t cols = 1;
    std::uint32_t samples = 1;
    float mean = 0.0f;
    bool has_deltas = false;
    std::vector<float> values;
};

struct color_matrix {
    std::uint32_t illuminant = 0;
    std::uint32_t rows = 0;
    std::uint32_t cols = 0;
    std::vector<float> values;
};

struct preview_info {
    std::size_t index = 0;
    std::uint32_t width = 0;
    std::uint32_t height = 0;
    flashraw_preview_encoding encoding = FLASHRAW_PREVIEW_UNKNOWN;
    flashraw_preview_kind kind = FLASHRAW_PREVIEW_KIND_UNKNOWN;
    std::uint32_t orientation = 1;
    std::uint64_t offset = 0;
    std::uint64_t length = 0;
};

struct decode_stats {
    std::uint32_t threads = 0;
    double total_ms = 0.0;
    std::uint64_t input_bytes = 0;
    std::uint64_t output_bytes = 0;
    /// Milliseconds per flashraw_stage value.
    std::array<double, 11> stage_ms{};
};

struct open_options {
    /// Maximum width or height (0 = library default).
    std::uint32_t max_dimension = 0;
    /// Maximum number of samples (0 = library default).
    std::uint64_t max_samples = 0;
    /// X3F: 0 what developing needs of the CAMF block, 1 none of it, 2 all of it.
    std::uint32_t camf = 0;
    /// X3F: fail on a damaged CAMF block.
    bool strict_camf = false;

    flashraw_open_options to_c() const {
        flashraw_open_options o;
        detail::check(flashraw_open_options_init(&o));
        o.max_dimension = max_dimension;
        o.max_samples = max_samples;
        o.camf = camf;
        o.strict_camf = strict_camf ? 1 : 0;
        return o;
    }
};

/// A flag that stops a running decode: put it in `decode_options::cancel`, then call `cancel()` from
/// any thread. The decode throws `cancelled_error` soon after. Copies share the same flag.
class cancel_token {
public:
    cancel_token() : h_(flashraw_cancel_token_new(), &flashraw_cancel_token_free) {
        if (!h_) throw error(FLASHRAW_ERROR_OUT_OF_MEMORY, "OutOfMemory", "out of memory", "");
    }

    /// Ask every decode using this token to stop. Safe to call from any thread, any number of times.
    void cancel() const noexcept { flashraw_cancel_token_cancel(h_.get()); }
    /// Whether `cancel()` has been called.
    bool cancelled() const noexcept { return flashraw_cancel_token_is_cancelled(h_.get()) != 0; }
    const flashraw_cancel_token *get() const noexcept { return h_.get(); }

private:
    std::shared_ptr<flashraw_cancel_token> h_;
};

struct decode_options {
    flashraw::backend backend = flashraw::backend::automatic;
    /// What to produce. Required.
    flashraw::output_format output = flashraw::output_format::unspecified;
    flashraw::demosaic demosaic = flashraw::demosaic::auto_;
    flashraw::highlights highlights = flashraw::highlights::auto_;
    flashraw::white_balance white_balance = flashraw::white_balance::as_shot;
    /// Red, green and blue multipliers of the camera RGB, replacing `white_balance` (all zero: not set).
    std::array<float, 3> white_balance_multipliers = {0.0f, 0.0f, 0.0f};
    /// Smoothing of the edge-aware demosaic (CPU only unless automatic).
    flashraw::noise_reduction noise_reduction = flashraw::noise_reduction::automatic;
    /// Brightness and colour noise reduction of the RGB outputs, 0 (none) to 1 (CPU and GPU).
    float luma_noise_reduction = 0.0f;
    float chroma_noise_reduction = 0.0f;
    /// Tone of the display outputs (rgba8, rgb16): standard (the default: the camera's
    /// brightness offset and an S-curve) or linear (none).
    flashraw::tone tone = flashraw::tone::auto_;
    /// Correct the lateral chromatic aberration of Bayer frames (RGB outputs, CPU only).
    bool chromatic_aberration = false;
    flashraw::corruption_policy corruption = flashraw::corruption_policy::recover;
    /// Worker threads (0 = all cores).
    unsigned threads = 0;
    /// Crop RGB outputs to the default crop.
    bool crop = true;
    /// Apply DNG opcode lists.
    bool apply_opcodes = true;
    /// Linear float outputs: apply the DNG gain table map (see `flashraw_decode_options`).
    bool apply_gain_table_map = false;
    /// Decode only this region (sensor-buffer coordinates).
    std::optional<flashraw::rect> region;
    /// Limits (0 = the file's open limits).
    std::uint32_t max_dimension = 0;
    std::uint64_t max_samples = 0;
    /// RGB outputs: exposure in EV and black/white points in linear units.
    float exposure = 0.0f;
    float black_point = 0.0f;
    float white_point = 1.0f;
    /// RGB outputs of undecodable sensor data: return the embedded full-size preview.
    bool preview_fallback = false;
    /// Colour space of the RGB outputs.
    flashraw::color_space color_space = flashraw::color_space::srgb;
    /// ICC profile to convert the RGB outputs to instead of `color_space`; needs
    /// `icc_supported()`. The bytes must outlive the `decode()` call.
    const std::uint8_t *output_profile = nullptr;
    std::size_t output_profile_len = 0;
    flashraw::rendering_intent intent = flashraw::rendering_intent::perceptual;
    bool black_point_compensation = false;
    /// DNG camera profile (the bytes of a `.dcp` file) to render the RGB outputs with. The
    /// bytes must outlive the `decode()` call. CPU only.
    const std::uint8_t *camera_profile = nullptr;
    std::size_t camera_profile_len = 0;
    /// Use the camera profile embedded in the DNG (an error when it has none).
    bool camera_profile_embedded = false;
    /// Lets another thread stop the decode (see `cancel_token`).
    std::optional<flashraw::cancel_token> cancel;
    /// Lens correction of the RGB outputs from the file's own calibration: `FLASHRAW_LENS_*`
    /// flags (0: none).
    std::uint32_t lens_correction = 0;
    flashraw::lens_policy lens_policy = flashraw::lens_policy::on;
    flashraw::lens_crop lens_crop = flashraw::lens_crop::preserve;
    flashraw::lens_resampling lens_resampling = flashraw::lens_resampling::bicubic;
    /// Strengths of the distortion, aberration and vignetting corrections (0 to 2).
    std::array<float, 3> lens_strength = {1.0f, 1.0f, 1.0f};
    /// Let a forced GPU (`backend::gpu`, GPU-resident outputs) use a software adapter.
    /// Limits on the result's pixels and the decode's estimated memory in bytes (0: none).
    std::uint64_t max_output_pixels = 0;
    std::uint64_t max_memory = 0;
    bool allow_software_gpu = false;

    flashraw_decode_options to_c() const {
        flashraw_decode_options o;
        detail::check(flashraw_decode_options_init(&o));
        o.backend = static_cast<std::int32_t>(backend);
        o.output = static_cast<std::int32_t>(output);
        o.demosaic = static_cast<std::int32_t>(demosaic);
        o.highlights = static_cast<std::int32_t>(highlights);
        o.white_balance = static_cast<std::int32_t>(white_balance);
        o.noise_reduction = static_cast<std::int32_t>(noise_reduction);
        for (int i = 0; i < 3; ++i) o.white_balance_multipliers[i] = white_balance_multipliers[i];
        o.chromatic_aberration = chromatic_aberration ? 1 : 0;
        o.luma_noise_reduction = luma_noise_reduction;
        o.chroma_noise_reduction = chroma_noise_reduction;
        o.tone = static_cast<std::int32_t>(tone);
        o.corruption_policy = static_cast<std::int32_t>(corruption);
        o.threads = threads;
        o.crop = crop ? 1 : 0;
        o.apply_opcodes = apply_opcodes ? 1 : 0;
        o.apply_gain_table_map = apply_gain_table_map ? 1 : 0;
        if (region) {
            o.use_region = 1;
            o.region = *region;
        }
        o.max_dimension = max_dimension;
        o.max_samples = max_samples;
        o.exposure = exposure;
        o.black_point = black_point;
        o.white_point = white_point;
        o.preview_fallback = preview_fallback ? 1 : 0;
        o.color_space = static_cast<std::int32_t>(color_space);
        o.output_profile = output_profile;
        o.output_profile_len = output_profile_len;
        o.intent = static_cast<std::int32_t>(intent);
        o.black_point_compensation = black_point_compensation ? 1 : 0;
        o.camera_profile = camera_profile;
        o.camera_profile_len = camera_profile_len;
        o.camera_profile_embedded = camera_profile_embedded ? 1 : 0;
        o.cancel = cancel ? cancel->get() : nullptr;
        o.lens_correction = lens_correction;
        o.lens_policy = static_cast<std::int32_t>(lens_policy);
        o.lens_crop = static_cast<std::int32_t>(lens_crop);
        o.lens_resampling = static_cast<std::int32_t>(lens_resampling);
        o.lens_distortion_strength = lens_strength[0];
        o.lens_aberration_strength = lens_strength[1];
        o.lens_vignetting_strength = lens_strength[2];
        o.allow_software_gpu = allow_software_gpu ? 1u : 0u;
        o.max_output_pixels = max_output_pixels;
        o.max_memory = max_memory;
        return o;
    }
};

namespace detail {

template <class Handle, class F> std::optional<cfa_pattern> cfa(const Handle *h, F get) {
    flashraw_cfa c{};
    if (!get(h, &c)) return std::nullopt;
    cfa_pattern p;
    p.width = c.width;
    p.height = c.height;
    p.colors.assign(c.colors, c.colors + c.width * c.height);
    return p;
}

template <class Handle, class F> black_level black(const Handle *h, F get) {
    flashraw_black_level info{};
    std::size_t n = get(h, &info, nullptr, 0);
    black_level b;
    b.values.resize(n);
    get(h, &info, b.values.data(), b.values.size());
    b.rows = info.rows;
    b.cols = info.cols;
    b.samples = info.samples;
    b.mean = info.mean;
    b.has_deltas = info.has_deltas != 0;
    return b;
}

template <class Handle, class F> std::vector<std::uint32_t> white(const Handle *h, F get) {
    std::vector<std::uint32_t> v(get(h, nullptr, 0));
    get(h, v.data(), v.size());
    return v;
}

template <class Handle, class F> std::optional<std::array<float, 4>> wb(const Handle *h, F get) {
    std::array<float, 4> c{};
    if (!get(h, c.data())) return std::nullopt;
    return c;
}

template <class Handle, class Count, class Get>
std::vector<color_matrix> matrices(const Handle *h, matrix_kind kind, Count count, Get get) {
    std::vector<color_matrix> out;
    std::size_t n = count(h, static_cast<std::int32_t>(kind));
    for (std::size_t i = 0; i < n; ++i) {
        flashraw_color_matrix m{};
        if (get(h, static_cast<std::int32_t>(kind), i, &m) != FLASHRAW_OK) continue; // oversized: JSON only
        color_matrix c;
        c.illuminant = m.illuminant;
        c.rows = m.rows;
        c.cols = m.cols;
        c.values.assign(m.values, m.values + m.rows * m.cols);
        out.push_back(std::move(c));
    }
    return out;
}

struct file_deleter {
    void operator()(flashraw_file *f) const noexcept { flashraw_file_free(f); }
};
struct frame_deleter {
    void operator()(flashraw_frame *f) const noexcept { flashraw_frame_free(f); }
};
struct foveon_deleter {
    void operator()(flashraw_foveon_sensor *s) const noexcept { flashraw_foveon_sensor_free(s); }
};
struct camf_deleter {
    void operator()(flashraw_camf *c) const noexcept { flashraw_camf_free(c); }
};

} // namespace detail

// ---------------------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------------------

/// A decoded frame. Owns its samples; independent of the file it came from.
class frame {
public:
    explicit frame(flashraw_frame *f) : f_(f) {}

    /// The underlying C handle (still owned by this object).
    const flashraw_frame *get() const noexcept { return f_.get(); }
    /// Give up ownership of the C handle.
    flashraw_frame *release() noexcept { return f_.release(); }

    std::uint32_t width() const { return flashraw_frame_width(h()); }
    std::uint32_t height() const { return flashraw_frame_height(h()); }
    /// Samples per pixel.
    std::uint32_t cpp() const { return flashraw_frame_cpp(h()); }
    flashraw::sample_type sample_type() const { return static_cast<flashraw::sample_type>(flashraw_frame_sample_type(h())); }
    flashraw::output_format output() const {
        return static_cast<flashraw::output_format>(flashraw_frame_output_format(h()));
    }
    std::uint32_t bits_per_sample() const { return flashraw_frame_bits_per_sample(h()); }
    /// Colour space of the RGB samples (`custom` after an output profile).
    flashraw::color_space color_space() const {
        return static_cast<flashraw::color_space>(flashraw_frame_color_space(h()));
    }
    /// ICC profile describing the RGB samples, for tagging files; empty for raw outputs.
    std::vector<std::uint8_t> icc_profile() const {
        std::size_t n = 0;
        const std::uint8_t *p = flashraw_frame_icc_profile(h(), &n);
        return p ? std::vector<std::uint8_t>(p, p + n) : std::vector<std::uint8_t>();
    }
    /// What the finished photo does after a linear RGB frame (`flashraw_frame_tone_hint`):
    /// the exposure in stops and the `(input, output)` tone curve; empty for other frames.
    struct tone_hint_t {
        double exposure = 0.0;
        std::vector<std::array<float, 2>> curve;
    };
    std::optional<tone_hint_t> tone_hint() const {
        double exposure = 0.0;
        const float *points = nullptr;
        std::size_t count = 0;
        if (!flashraw_frame_tone_hint(h(), &exposure, &points, &count)) return std::nullopt;
        tone_hint_t t{exposure, {}};
        t.curve.reserve(count);
        for (std::size_t i = 0; i < count; ++i) t.curve.push_back({points[2 * i], points[2 * i + 1]});
        return t;
    }
    /// What the lens correction did (`flashraw_frame_lens_report`); empty when none was asked.
    std::optional<flashraw_lens_report> lens_report() const {
        flashraw_lens_report r{};
        r.size = sizeof(r);
        if (!flashraw_frame_lens_report(h(), &r)) return std::nullopt;
        return r;
    }
    /// EXIF orientation still to apply (1 for RGBA8).
    std::uint32_t orientation() const { return flashraw_frame_orientation(h()); }
    flashraw::sensor_layout sensor_layout() const {
        return static_cast<flashraw::sensor_layout>(flashraw_frame_sensor_layout(h()));
    }

    /// Raw sample bytes.
    span<const std::uint8_t> bytes() const {
        return span<const std::uint8_t>(static_cast<const std::uint8_t *>(flashraw_frame_data(h())), flashraw_frame_data_len(h()));
    }
    /// Samples as T (std::uint8_t, std::uint16_t or float); throws invalid_argument_error
    /// when T does not match sample_type().
    template <class T> span<const T> samples() const {
        static_assert(std::is_same<T, std::uint8_t>::value || std::is_same<T, std::uint16_t>::value ||
                          std::is_same<T, float>::value,
                      "samples<T>: T must be std::uint8_t, std::uint16_t or float");
        flashraw::sample_type want = std::is_same<T, std::uint8_t>::value    ? flashraw::sample_type::u8
                                     : std::is_same<T, std::uint16_t>::value ? flashraw::sample_type::u16
                                                                             : flashraw::sample_type::f32;
        if (sample_type() != want)
            throw invalid_argument_error(FLASHRAW_ERROR_INVALID_ARGUMENT, "InvalidArgument",
                                         "flashraw::frame::samples: element type does not match the frame", "");
        return span<const T>(static_cast<const T *>(flashraw_frame_data(h())), flashraw_frame_sample_count(h()));
    }
    span<const std::uint8_t> u8() const { return samples<std::uint8_t>(); }
    span<const std::uint16_t> u16() const { return samples<std::uint16_t>(); }
    span<const float> f32() const { return samples<float>(); }
    /// Half-float samples (`output_format::linear_rgb_f16`) as IEEE binary16 bit patterns;
    /// throws invalid_argument_error for other frames.
    span<const std::uint16_t> f16_bits() const {
        if (sample_type() != flashraw::sample_type::f16)
            throw invalid_argument_error(FLASHRAW_ERROR_INVALID_ARGUMENT, "InvalidArgument",
                                         "flashraw::frame::f16_bits: the frame does not hold half floats", "");
        return span<const std::uint16_t>(static_cast<const std::uint16_t *>(flashraw_frame_data(h())),
                                         flashraw_frame_sample_count(h()));
    }

    rect active_area() const {
        rect r{};
        detail::check(flashraw_frame_active_area(h(), &r));
        return r;
    }
    rect crop() const {
        rect r{};
        detail::check(flashraw_frame_crop(h(), &r));
        return r;
    }
    /// Origin in sensor-buffer coordinates (non-zero for region decodes).
    std::pair<std::uint32_t, std::uint32_t> origin() const {
        std::uint32_t x = 0, y = 0;
        detail::check(flashraw_frame_origin(h(), &x, &y));
        return {x, y};
    }
    std::optional<cfa_pattern> cfa() const { return detail::cfa(h(), flashraw_frame_cfa); }
    /// CFA colour at frame coordinates, or -1 without a CFA.
    int color_at(std::uint32_t x, std::uint32_t y) const { return flashraw_frame_color_at(h(), x, y); }
    flashraw::black_level black_level() const { return detail::black(h(), flashraw_frame_black_level); }
    std::vector<std::uint32_t> white_level() const { return detail::white(h(), flashraw_frame_white_level); }
    std::optional<std::array<float, 4>> white_balance() const { return detail::wb(h(), flashraw_frame_white_balance); }
    /// True when the camera already applied `white_balance()` to the samples (Sony lossless
    /// YCbCr M/S, Nikon sNEF): do not apply it again.
    bool white_balance_applied() const { return flashraw_frame_white_balance_applied(h()); }
    std::vector<color_matrix> color_matrices(matrix_kind kind = matrix_kind::color) const {
        return detail::matrices(h(), kind, flashraw_frame_color_matrix_count, flashraw_frame_color_matrix);
    }

    /// True when some samples were zero-filled while recovering from corrupt input, or the
    /// embedded preview was substituted (`from_preview()`).
    bool is_incomplete() const { return flashraw_frame_is_incomplete(h()); }
    /// True when `decode_options::preview_fallback` returned the embedded preview.
    bool from_preview() const { return flashraw_frame_source(h()) == FLASHRAW_SOURCE_PREVIEW; }
    std::vector<std::string> warnings() const {
        std::vector<std::string> w;
        std::size_t n = flashraw_frame_warning_count(h());
        for (std::size_t i = 0; i < n; ++i) w.push_back(detail::str(flashraw_frame_warning(h(), i)));
        return w;
    }
    decode_stats stats() const {
        flashraw_decode_stats s{};
        s.size = sizeof s;
        detail::check(flashraw_frame_stats(h(), &s));
        decode_stats d;
        d.threads = s.threads;
        d.total_ms = s.total_ms;
        d.input_bytes = s.input_bytes;
        d.output_bytes = s.output_bytes;
        for (std::size_t i = 0; i < d.stage_ms.size(); ++i) d.stage_ms[i] = s.stage_ms[i];
        return d;
    }
    /// Backend that decoded the frame, e.g. "CPU AVX2 x16 threads".
    std::string backend() const { return detail::str(flashraw_frame_backend(h())); }
    /// Full description as JSON (geometry, calibration, statistics, warnings).
    std::string json() const { return detail::take_string(flashraw_frame_json(h())); }

private:
    const flashraw_frame *h() const {
        if (!f_)
            throw invalid_argument_error(FLASHRAW_ERROR_INVALID_ARGUMENT, "InvalidArgument",
                                         "flashraw::frame used after move", "");
        return f_.get();
    }
    std::unique_ptr<flashraw_frame, detail::frame_deleter> f_;
};

// ---------------------------------------------------------------------------------------
// Sigma X3F
// ---------------------------------------------------------------------------------------

/// The sensor planes of an X3F file as stored (file::foveon_sensor()).
class foveon_sensor {
public:
    explicit foveon_sensor(flashraw_foveon_sensor *s) : s_(s) {}
    /// Layer 0 (bottom), 1 (middle) or 2 (top); `data` lives as long as this object.
    flashraw_foveon_plane plane(std::uint32_t layer) const {
        flashraw_foveon_plane p{};
        p.size = sizeof(p);
        detail::check(flashraw_foveon_sensor_plane(s_.get(), layer, &p));
        return p;
    }

private:
    std::unique_ptr<flashraw_foveon_sensor, detail::foveon_deleter> s_;
};

/// The complete CAMF block of an X3F file (file::camf()).
class camf_document {
public:
    explicit camf_document(flashraw_camf *c) : c_(c) {}
    std::uint32_t compression() const { return flashraw_camf_compression(c_.get()); }
    std::size_t size() const { return flashraw_camf_entry_count(c_.get()); }
    flashraw_camf_entry entry(std::size_t i) const {
        flashraw_camf_entry e{};
        e.size = sizeof(e);
        detail::check(flashraw_camf_get_entry(c_.get(), i, &e));
        return e;
    }
    /// The pairs of a property-list entry.
    std::vector<std::pair<std::string, std::string>> properties(std::size_t i) const {
        std::vector<std::pair<std::string, std::string>> out;
        const std::size_t n = flashraw_camf_property_count(c_.get(), i);
        for (std::size_t k = 0; k < n; ++k) {
            const char *key = nullptr;
            const char *value = nullptr;
            detail::check(flashraw_camf_property(c_.get(), i, k, &key, &value));
            out.emplace_back(key, value);
        }
        return out;
    }
    /// The whole decompressed block.
    span<const std::uint8_t> data() const {
        std::size_t len = 0;
        const std::uint8_t *p = flashraw_camf_data(c_.get(), &len);
        return span<const std::uint8_t>(p, len);
    }

private:
    std::unique_ptr<flashraw_camf, detail::camf_deleter> c_;
};

// ---------------------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------------------

/// An opened RAW file: metadata and previews immediately, pixels via decode().
class file {
public:
    /// Open a file from disk (memory-mapped). `path` is UTF-8.
    static file open(const std::string &path, const open_options &opts = {}) {
        flashraw_open_options o = opts.to_c();
        flashraw_file *f = nullptr;
        detail::check(flashraw_open_path(path.c_str(), &o, &f));
        return file(f);
    }
    /// Open bytes in memory without copying: `data` must outlive the returned object.
    static file open_memory(const void *data, std::size_t len, const open_options &opts = {}) {
        flashraw_open_options o = opts.to_c();
        flashraw_file *f = nullptr;
        detail::check(flashraw_open_memory(static_cast<const std::uint8_t *>(data), len, &o, &f));
        return file(f);
    }
    /// Open a copy of bytes in memory (`data` may be released afterwards).
    static file open_memory_copy(const void *data, std::size_t len, const open_options &opts = {}) {
        flashraw_open_options o = opts.to_c();
        flashraw_file *f = nullptr;
        detail::check(flashraw_open_memory_copy(static_cast<const std::uint8_t *>(data), len, &o, &f));
        return file(f);
    }

    explicit file(flashraw_file *f) : f_(f) {}

    /// The underlying C handle (still owned by this object).
    const flashraw_file *get() const noexcept { return f_.get(); }
    /// Give up ownership of the C handle.
    flashraw_file *release() noexcept { return f_.release(); }

    /// A metadata string (flashraw_string_key), or nullopt when not recorded.
    std::optional<std::string> string(flashraw_string_key key) const {
        return detail::opt_str(flashraw_file_string(h(), static_cast<std::int32_t>(key)));
    }
    std::string make() const { return detail::str(flashraw_file_make(h())); }
    std::string model() const { return detail::str(flashraw_file_model(h())); }
    std::string canonical_make() const { return detail::str(flashraw_file_canonical_make(h())); }
    std::string canonical_model() const { return detail::str(flashraw_file_canonical_model(h())); }
    /// "<canonical make> <canonical model>".
    std::string camera() const { return string(FLASHRAW_STRING_CAMERA).value_or(std::string()); }
    /// "DNG", "NEF", "CR3", ...
    std::string format_name() const { return detail::str(flashraw_file_format_name(h())); }
    std::optional<std::string> lens() const { return string(FLASHRAW_STRING_LENS_MODEL); }
    std::optional<std::string> capture_time() const { return string(FLASHRAW_STRING_CAPTURE_TIME); }

    std::uint32_t raw_width() const { return flashraw_file_raw_width(h()); }
    std::uint32_t raw_height() const { return flashraw_file_raw_height(h()); }
    /// Size after the default crop.
    std::uint32_t width() const { return flashraw_file_width(h()); }
    std::uint32_t height() const { return flashraw_file_height(h()); }
    std::uint32_t cpp() const { return flashraw_file_cpp(h()); }
    std::uint32_t bits_per_sample() const { return flashraw_file_bits_per_sample(h()); }
    bool is_float() const { return flashraw_file_is_float(h()); }
    std::uint32_t orientation() const { return flashraw_file_orientation(h()); }
    flashraw::sensor_layout sensor_layout() const {
        return static_cast<flashraw::sensor_layout>(flashraw_file_sensor_layout(h()));
    }
    rect active_area() const {
        rect r{};
        detail::check(flashraw_file_active_area(h(), &r));
        return r;
    }
    rect crop() const {
        rect r{};
        detail::check(flashraw_file_crop(h(), &r));
        return r;
    }
    std::optional<cfa_pattern> cfa() const { return detail::cfa(h(), flashraw_file_cfa); }
    flashraw::black_level black_level() const { return detail::black(h(), flashraw_file_black_level); }
    std::vector<std::uint32_t> white_level() const { return detail::white(h(), flashraw_file_white_level); }
    std::optional<std::array<float, 4>> white_balance() const { return detail::wb(h(), flashraw_file_white_balance); }
    /// True when the camera already applied `white_balance()` to the samples (Sony lossless
    /// YCbCr M/S, Nikon sNEF): RGB outputs develop with unit multipliers; do not apply it to
    /// raw outputs again.
    bool white_balance_applied() const { return flashraw_file_white_balance_applied(h()); }
    std::vector<color_matrix> color_matrices(matrix_kind kind = matrix_kind::color) const {
        return detail::matrices(h(), kind, flashraw_file_color_matrix_count, flashraw_file_color_matrix);
    }

    std::optional<std::uint32_t> iso() const { return opt(flashraw_file_iso); }
    /// Seconds.
    std::optional<double> exposure_time() const { return opt(flashraw_file_exposure_time); }
    std::optional<float> f_number() const { return opt(flashraw_file_f_number); }
    /// Millimetres.
    std::optional<float> focal_length() const { return opt(flashraw_file_focal_length); }

    std::vector<preview_info> previews() const {
        std::vector<preview_info> out;
        std::size_t n = flashraw_file_preview_count(h());
        for (std::size_t i = 0; i < n; ++i) {
            flashraw_preview_info p{};
            p.size = sizeof p;
            detail::check(flashraw_file_preview_info(h(), i, &p));
            preview_info q;
            q.index = i;
            q.width = p.width;
            q.height = p.height;
            q.encoding = static_cast<flashraw_preview_encoding>(p.encoding);
            q.kind = static_cast<flashraw_preview_kind>(p.kind);
            q.orientation = p.orientation;
            q.offset = p.offset;
            q.length = p.length;
            out.push_back(q);
        }
        return out;
    }
    /// Index of the largest preview, if any.
    std::optional<std::size_t> largest_preview() const {
        std::int64_t i = flashraw_file_largest_preview(h());
        if (i < 0) return std::nullopt;
        return static_cast<std::size_t>(i);
    }
    /// Bytes of preview `index` (e.g. a JPEG file), zero-copy: valid while this file lives.
    span<const std::uint8_t> preview_bytes(std::size_t index) const {
        std::size_t len = 0;
        const std::uint8_t *p = flashraw_file_preview_bytes(h(), index, &len);
        if (!p) detail::throw_status(flashraw_last_error_code());
        return span<const std::uint8_t>(p, len);
    }

    /// EXIF metadata as a standalone TIFF stream, zero-copy: valid while this file lives. Empty
    /// when the file has none.
    span<const std::uint8_t> exif_bytes() const { return optional_bytes(flashraw_file_exif_bytes); }
    /// XMP packet (UTF-8 XML), zero-copy: valid while this file lives. Empty when the file has none.
    span<const std::uint8_t> xmp_bytes() const { return optional_bytes(flashraw_file_xmp_bytes); }

    /// The sensor planes of an X3F file as stored.
    foveon_sensor foveon() const {
        flashraw_foveon_sensor *s = nullptr;
        detail::check(flashraw_file_foveon_sensor(h(), &s));
        return foveon_sensor(s);
    }
    /// The complete CAMF block of an X3F file; throws when there is none.
    camf_document camf() const {
        flashraw_camf *c = nullptr;
        detail::check(flashraw_file_camf(h(), &c));
        return camf_document(c);
    }

    /// What the file records about its lens (`flashraw_file_lens_info`).
    flashraw_lens_info lens_info() const {
        flashraw_lens_info i{};
        i.size = sizeof(i);
        detail::check(flashraw_file_lens_info(h(), &i));
        return i;
    }

    /// All metadata as JSON.
    std::string metadata_json() const { return detail::take_string(flashraw_file_metadata_json(h())); }

    /// Decode the sensor data. Safe to call concurrently on the same file.
    frame decode(const decode_options &opts = {}) const {
        flashraw_decode_options o = opts.to_c();
        flashraw_frame *fr = nullptr;
        detail::check(flashraw_decode(h(), &o, &fr));
        return frame(fr);
    }

private:
    const flashraw_file *h() const {
        if (!f_)
            throw invalid_argument_error(FLASHRAW_ERROR_INVALID_ARGUMENT, "InvalidArgument",
                                         "flashraw::file used after move", "");
        return f_.get();
    }
    span<const std::uint8_t> optional_bytes(const std::uint8_t *(*getter)(const flashraw_file *, std::size_t *)) const {
        std::size_t len = 0;
        const std::uint8_t *p = getter(h(), &len);
        if (!p) {
            if (flashraw_last_error_code() != FLASHRAW_ERROR_NOT_AVAILABLE) detail::throw_status(flashraw_last_error_code());
            return span<const std::uint8_t>();
        }
        return span<const std::uint8_t>(p, len);
    }
    template <class T> std::optional<T> opt(bool (*getter)(const flashraw_file *, T *)) const {
        T v{};
        if (!getter(h(), &v)) return std::nullopt;
        return v;
    }
    std::unique_ptr<flashraw_file, detail::file_deleter> f_;
};

// ---------------------------------------------------------------------------------------
// Free functions
// ---------------------------------------------------------------------------------------

/// Library version, e.g. "0.1.0".
inline std::string version() { return detail::str(flashraw_version()); }

/// True when the bytes look like a supported RAW file.
inline bool supports(const void *data, std::size_t len) {
    return flashraw_supports(static_cast<const std::uint8_t *>(data), len);
}

/// Detected format name ("DNG", "NEF", ...), or nullopt.
inline std::optional<std::string> detect_format(const void *data, std::size_t len) {
    return detail::opt_str(flashraw_detect_format(static_cast<const std::uint8_t *>(data), len));
}

/// True when the GPU backend is compiled in and an adapter is available.
inline bool gpu_available() { return flashraw_gpu_available(); }
/// True when this build converts to arbitrary ICC profiles (`decode_options::output_profile`).
inline bool icc_supported() { return flashraw_icc_supported(); }
/// Standard ICC profile of a built-in colour space (`linear`: linear-curve variant).
inline std::vector<std::uint8_t> icc_profile(color_space cs, bool linear = false) {
    std::int32_t c = static_cast<std::int32_t>(cs);
    std::vector<std::uint8_t> v(flashraw_icc_profile(c, linear, nullptr, 0));
    if (!v.empty()) flashraw_icc_profile(c, linear, v.data(), v.size());
    return v;
}

} // namespace flashraw

#endif // FLASHRAW_HPP
