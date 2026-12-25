// BGRA8 or FP16 scRGB to BT.709 limited-range NV12. Two passes: luma into the Y plane
// (full size, R8) and chroma into the UV plane (half size, R8G8).
// FP16 input is tone mapped as in the S6 spike: divide by SDR white, scale down the pixels
// that are still above 1 by their largest channel (keeps the hue), then encode using
// the capture's SDR curve.
// Chroma is left-sited (the H.264 / BT.709 default, MPEG-2 style): the sample for luma columns
// 2x and 2x+1 sits at column 2x, filtered 1:2:1 over columns 2x-1, 2x, 2x+1 and averaged over
// the two rows. Reads outside the source repeat the edge pixel, which also pads an odd size.

Texture2D<float4> src : register(t0);

cbuffer Params : register(b0) {
    float inv_white;  // 1 / SDR white as an scRGB multiple (1.0 is 80 nits)
    float input_mode; // BGRA SDR, scRGB to SDR, scRGB to PQ, packed PQ
    float2 size;      // source size in pixels
    float inv_gamma;  // 0 uses sRGB; otherwise 1 / desktop gamma
    float3 padding;
};

float4 vertex(uint id : SV_VertexID) : SV_Position {
    return float4(id == 1 ? 3.0 : -1.0, id == 2 ? -3.0 : 1.0, 0.0, 1.0);
}

float3 encode_srgb(float3 value) {
    return lerp(12.92 * value, 1.055 * pow(value, 1.0 / 2.4) - 0.055,
                step(0.0031308, value));
}

float3 scrgb_to_pq(float3 value) {
    // scRGB is linear BT.709 with 1.0 == 80 nits. ST 2084 uses 10,000 nits.
    const float3x3 to_bt2020 = float3x3(
        0.627404, 0.329283, 0.043313,
        0.069097, 0.919540, 0.011362,
        0.016391, 0.088013, 0.895595);
    float3 p = pow(saturate(mul(to_bt2020, value) * 0.008), 2610.0 / 16384.0);
    return pow((3424.0 / 4096.0 + (2413.0 / 128.0) * p)
             / (1.0 + (2392.0 / 128.0) * p), 2523.0 / 32.0);
}

bool keep_hdr() { return input_mode >= 2.0; }

// Nonlinear source RGB in the recorded colour space.
float3 fetch(int2 p) {
    p = clamp(p, int2(0, 0), int2(size) - 1);
    float3 c = src.Load(int3(p, 0)).rgb;
    if (input_mode == 2.0)
        return scrgb_to_pq(c);
    if (input_mode != 1.0)
        return c;
    c *= inv_white;
    float peak = max(c.r, max(c.g, c.b));
    if (peak > 1.000977)
        c /= peak;
    c = saturate(c);
    return inv_gamma > 0.0 ? pow(c, inv_gamma) : encode_srgb(c);
}

float luma(float3 c) {
    return dot(c, keep_hdr() ? float3(0.2627, 0.6780, 0.0593) : float3(0.2126, 0.7152, 0.0722));
}

float luma_pass(float4 position : SV_Position) : SV_Target {
    float y = luma(fetch(int2(position.xy)));
    // P010 stores the code in the high ten bits of each UNORM16 pixel.
    if (keep_hdr())
        return round(64.0 + 876.0 * y) * (64.0 / 65535.0);
    return (16.0 + 219.0 * y) / 255.0;
}

float3 row(int2 o) {
    return fetch(o + int2(-1, 0)) + 2.0 * fetch(o) + fetch(o + int2(1, 0));
}

float2 chroma_pass(float4 position : SV_Position) : SV_Target {
    int2 o = int2(position.xy) * 2;
    float3 c = (row(o) + row(o + int2(0, 1))) / 8.0;
    float y = luma(c);
    if (keep_hdr()) {
        float2 cc = (c.br - y) / float2(1.8814, 1.4746);
        return round(512.0 + 896.0 * cc) * (64.0 / 65535.0);
    }
    float cb = (c.b - y) / 1.8556;
    float cr = (c.r - y) / 1.5748;
    return float2(128.0 + 224.0 * cb, 128.0 + 224.0 * cr) / 255.0;
}
