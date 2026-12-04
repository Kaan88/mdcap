Texture2D<float4> desktop : register(t0);

cbuffer Scene : register(b0) {
    int4 selection;
    int2 source_size;
    int rotation;
    int live;
};

float4 vertex_main(uint vertex : SV_VertexID) : SV_Position {
    float2 xy = float2((vertex << 1) & 2, vertex & 2);
    return float4(xy * float2(2, -2) + float2(-1, 1), 0, 1);
}

float4 pixel_main(float4 position : SV_Position) : SV_Target {
    int2 pixel = int2(position.xy);
    bool inside = all(pixel >= selection.xy) && all(pixel < selection.zw);
    if (live) {
        bool edge = any(pixel < selection.xy + 2) || any(pixel >= selection.zw - 2);
        return (inside && edge) ? float4(0.2, 0.75, 1, 1) : float4(0, 0, 0, 0);
    }

    // Map a physical window pixel back to the unrotated duplication surface.
    int2 source = pixel;
    if (rotation == 2) {
        source = int2(pixel.y, source_size.y - 1 - pixel.x);
    } else if (rotation == 3) {
        source = source_size - 1 - pixel;
    } else if (rotation == 4) {
        source = int2(source_size.x - 1 - pixel.y, pixel.x);
    }
    float3 colour = desktop.Load(int3(source, 0)).rgb;
    return float4(colour * (inside ? 1.0 : 0.68), 1.0);
}
