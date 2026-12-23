import bevy_pbr::render::forward_io::VertexOutput;
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> color:vec4<f32>;
@fragment fn fragment(mesh:VertexOutput)->@location(0) vec4<f32>{
 let q=mesh.uv-0.5;
 let ambient=exp(-dot(q*vec2(3.4,5.0),q*vec2(3.4,5.0)))*0.10;
 let contact=exp(-dot((q+vec2(0.04,0.06))*vec2(5.0,11.0),(q+vec2(0.04,0.06))*vec2(5.0,11.0)))*0.16;
 return vec4(color.rgb,(ambient+contact)*color.a);
}
