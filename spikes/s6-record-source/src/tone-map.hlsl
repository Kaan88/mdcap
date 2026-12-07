Texture2D<float4> scRgb : register(t0);

float4 vertex(uint id : SV_VertexID) : SV_Position {
    return float4(id == 1 ? 3.0 : -1.0, id == 2 ? -3.0 : 1.0, 0.0, 1.0);
}

float3 encode_srgb(float3 value) {
    return lerp(12.92 * value, 1.055 * pow(value, 1.0 / 2.4) - 0.055,
                step(0.0031308, value));
}

float4 tone_map(float4 position : SV_Position) : SV_Target {
    float3 rgb = scRgb.Load(int3(position.xy, 0)).rgb / WHITE;
    float peak = max(rgb.r, max(rgb.g, rgb.b));
    // A half-float RGB checkpoint near SDR white can round slightly above 1.
    if (peak > 1.000977)
        rgb /= peak;
    return float4(encode_srgb(saturate(rgb)), 1.0);
}
