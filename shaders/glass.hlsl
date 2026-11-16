// All positions are in window pixels. The strip texture holds the wallpaper
// pixels behind the window (plus a margin), already mapped 1:1 to the screen.
cbuffer Params : register(b0)
{
    float2 window_size;
    float2 pill_origin;
    float2 pill_size;
    float2 strip_origin;
    float2 strip_size;
    float radius;
    float bevel;
    float4 tint;
    float refraction;
    float blur_lod;
    float scale;
    uint debug_mode;
};

Texture2D strip : register(t0);
SamplerState samp : register(s0);

struct VSOut
{
    float4 pos : SV_Position;
};

VSOut vs_main(uint id : SV_VertexID)
{
    float2 uv = float2((id << 1) & 2, id & 2);
    VSOut o;
    o.pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}

float sd_round_rect(float2 p, float2 half_size, float r)
{
    float2 q = abs(p) - half_size + r;
    return length(max(q, 0)) + min(max(q.x, q.y), 0) - r;
}

float3 linear_to_srgb(float3 c)
{
    c = saturate(c);
    float3 hi = 1.055 * pow(max(c, 1e-6), 1.0 / 2.4) - 0.055;
    return lerp(c * 12.92, hi, step(0.0031308, c));
}

float3 sample_bg(float2 wp)
{
    float2 uv = (wp - strip_origin) / strip_size;
    float2 texel = exp2(blur_lod) / strip_size;
    float3 acc = 0;
    float wsum = 0;
    for (int y = -2; y <= 2; y++)
    {
        for (int x = -2; x <= 2; x++)
        {
            float w = exp(-(x * x + y * y) / 3.0);
            acc += strip.SampleLevel(samp, uv + float2(x, y) * texel, blur_lod).rgb * w;
            wsum += w;
        }
    }
    return acc / wsum;
}

float4 ps_main(VSOut i) : SV_Target
{
    float2 p = i.pos.xy;
    float2 half_size = pill_size * 0.5;
    float2 lp = p - (pill_origin + half_size);
    float d = sd_round_rect(lp, half_size, radius);

    if (debug_mode == 1)
    {
        if (d > 0)
            return 0;
        float2 uv = (p - strip_origin) / strip_size;
        return float4(linear_to_srgb(strip.SampleLevel(samp, uv, 0).rgb), 1);
    }

    float alpha = saturate(0.5 - d);

    float shadow_d = sd_round_rect(lp - float2(0, 1.5 * scale), half_size, radius);
    float shadow = 0.30 * pow(saturate(1 - shadow_d / (7.0 * scale)), 2.0);

    if (alpha <= 0)
        return float4(0, 0, 0, shadow);

    float2 n = normalize(float2(
        sd_round_rect(lp + float2(1, 0), half_size, radius) - sd_round_rect(lp - float2(1, 0), half_size, radius),
        sd_round_rect(lp + float2(0, 1), half_size, radius) - sd_round_rect(lp - float2(0, 1), half_size, radius)) + 1e-6);

    // t is 1 at the rim and 0 once we are `bevel` pixels inside. The rim is a
    // circular-arc bevel, so the bend grows sharply right at the edge.
    float t = saturate(1 + d / bevel);
    float bend = 1 - sqrt(1 - t * t);
    float2 offset = -n * refraction * bend;

    float3 color;
    if (t > 0)
    {
        color.r = sample_bg(p + offset * 0.90).r;
        color.g = sample_bg(p + offset).g;
        color.b = sample_bg(p + offset * 1.10).b;
    }
    else
    {
        color = sample_bg(p);
    }

    float luma = dot(color, float3(0.2126, 0.7152, 0.0722));
    color = lerp(luma.xxx, color, 1.18);
    color = lerp(color, tint.rgb, tint.a);

    float2 light = normalize(float2(-0.45, -1.0));
    float ndl = dot(n, light);
    float rim = saturate(1 - abs(d + scale) / scale);
    float spec = pow(saturate(ndl), 1.5) * 0.55 + pow(saturate(-ndl), 3.0) * 0.22;
    color += rim * spec;
    color += bend * 0.05;

    // A blurred gradient shows 8-bit banding; half a level of noise hides it.
    float noise = frac(52.9829189 * frac(dot(p, float2(0.06711056, 0.00583715)))) - 0.5;
    float3 encoded = saturate(linear_to_srgb(color) + noise / 255.0);

    float a = alpha + shadow * (1 - alpha);
    return float4(encoded * alpha, a);
}
