import bevy_pbr::render::forward_io::VertexOutput;
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> viewport:vec4<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var image:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2) var image_sampler:sampler;
@fragment fn fragment(mesh:VertexOutput)->@location(0) vec4<f32> {
 let uv=(mesh.position.xy-viewport.xy)/viewport.zw;
 return textureSample(image,image_sampler,uv);
}
