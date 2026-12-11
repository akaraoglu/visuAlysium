// P0c exposure only: straight f32 signed/extended RGB; alpha bypasses math.
@group(0) @binding(0) var<storage, read> source: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> result: array<vec4<f32>>;
@compute @workgroup_size(64)
fn exposure(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= arrayLength(&source) { return; }
    let p = source[id.x];
    result[id.x] = vec4<f32>(p.rgb * 2.0, p.a);
}
