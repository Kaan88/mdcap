// BGRA8 or FP16 scRGB to BT.709 limited-range NV12. Two passes: luma into the Y plane
// (full size, R8) and chroma into the UV plane (half size, R8G8).
// FP16 input is tone mapped as in the S6 spike: divide by SDR white, scale down the pixels
// that are still above 1 by their largest channel (keeps the hue), sRGB-encode.
// Chroma is left-sited (the H.264 / BT.709 default, MPEG-2 style): the sample for luma columns
// 2x and 2x+1 sits at column 2x, filtered 1:2:1 over columns 2x-1, 2x, 2x+1 and averaged over
// the two rows. Reads outside the source repeat the edge pixel, which also pads an odd size.

Texture2D<float4> src : register(t0);

cbuffer Params : register(b0) {
    float inv_white;  // 1 / SDR white as an scRGB multiple (1.0 is 80 nits)
    float hdr;        // 1 when the source is FP16 scRGB
    float2 size;      // source size in pixels
};

float4 vertex(uint id : SV_VertexID) : SV_Position {
    return float4(id == 1 ? 3.0 : -1.0, id == 2 ? -3.0 : 1.0, 0.0, 1.0);
}

float3 encode_srgb(float3 value) {
    return lerp(12.92 * value, 1.055 * pow(value, 1.0 / 2.4) - 0.055,
                step(0.0031308, value));
}

// The picture as the SDR sRGB-encoded numbers the application drew.
float3 fetch(int2 p) {
    p = clamp(p, int2(0, 0), int2(size) - 1);
    float3 c = src.Load(int3(p, 0)).rgb;
    if (hdr < 0.5)
        return c;
    c *= inv_white;
    float peak = max(c.r, max(c.g, c.b));
    if (peak > 1.000977)
        c /= peak;
    return encode_srgb(saturate(c));
}

float luma(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

float luma_pass(float4 position : SV_Position) : SV_Target {
    float y = luma(fetch(int2(position.xy)));
    return (16.0 + 219.0 * y) / 255.0;
}

float3 row(int2 o) {
    return fetch(o + int2(-1, 0)) + 2.0 * fetch(o) + fetch(o + int2(1, 0));
}

float2 chroma_pass(float4 position : SV_Position) : SV_Target {
    int2 o = int2(position.xy) * 2;
    float3 c = (row(o) + row(o + int2(0, 1))) / 8.0;
    float y = luma(c);
    float cb = (c.b - y) / 1.8556;
    float cr = (c.r - y) / 1.5748;
    return float2(128.0 + 224.0 * cb, 128.0 + 224.0 * cr) / 255.0;
}
