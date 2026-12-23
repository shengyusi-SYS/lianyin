import bevy_pbr::render::forward_io::VertexOutput;
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var cover:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var cover_sampler:sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(2) var<uniform> params:vec4<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(3) var alternate:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(4) var alternate_sampler:sampler;
@fragment fn fragment(mesh:VertexOutput)->@location(0) vec4<f32> {
 let uv=mesh.uv;
 // At stable endpoints only one cover contributes. Keep both samples while
 // crossfading, without paying for the old image throughout normal playback.
 var c:vec3<f32>;
 if(params.y>=1.0){c=textureSample(alternate,alternate_sampler,uv).rgb;}
 else if(params.y<=0.0){c=textureSample(cover,cover_sampler,uv).rgb;}
 else {c=mix(textureSample(cover,cover_sampler,uv).rgb,textureSample(alternate,alternate_sampler,uv).rgb,params.y);}
 let sheen=exp(-pow((uv.x+uv.y*0.18-0.28-sin(params.x*0.12)*0.04)/0.30,2.0))*0.012;
 let top=1.0-smoothstep(0.0,0.003,uv.y);
 let left=1.0-smoothstep(0.0,0.002,uv.x);
 let bottom=1.0-smoothstep(0.0,0.002,1.0-uv.y);
 c+=vec3(sheen+top*0.035+left*0.012)*(1.0-c);
 c*=1.0-bottom*0.035;
 return vec4(c,1.0);
}
