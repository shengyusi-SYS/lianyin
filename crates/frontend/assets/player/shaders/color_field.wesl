// Palette-only field: cached independently of moving water and cover lighting.
import bevy_pbr::render::forward_io::VertexOutput;
import super::automatic_background::automatic_background;
struct Frame {
 base:vec4<f32>, accent:vec4<f32>, second:vec4<f32>, shadow:vec4<f32>,
 scene:vec4<f32>, cover:vec4<f32>, screen:vec4<f32>, look:vec4<f32>, motion:vec4<f32>,
}
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> p:Frame;
@fragment fn fragment(mesh:VertexOutput)->@location(0) vec4<f32> {
 let uv=vec2(mesh.uv.x,1.0-mesh.uv.y);
 let col=automatic_background(uv,p.scene.y,p.base.rgb,p.accent.rgb,p.second.rgb,p.shadow.rgb);
 return vec4(max(col,vec3(0.0)),1.0);
}
