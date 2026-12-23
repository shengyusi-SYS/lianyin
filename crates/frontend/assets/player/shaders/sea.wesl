import bevy_pbr::render::forward_io::VertexOutput;
import super::water_field::{surface_normal,water_depth};
struct Frame {
 base:vec4<f32>, accent:vec4<f32>, second:vec4<f32>, shadow:vec4<f32>,
 scene:vec4<f32>, cover:vec4<f32>, screen:vec4<f32>,
 // glow, reserved, reserved, wave strength
 look:vec4<f32>,
 // activity, image mix, text reveal, unused
 motion:vec4<f32>,
}
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> p:Frame;
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var normal_map:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2) var normal_sampler:sampler;
@fragment fn fragment(mesh:VertexOutput)->@location(0) vec4<f32> {
 let screen=vec2(mesh.world_position.x/p.screen.x+0.5,0.5-mesh.world_position.y/p.screen.y);
 let depth=water_depth(screen);
 let n=surface_normal(normal_map,normal_sampler,screen,p.scene.w,p.scene.x,p.look.w);
 let half_way=normalize(vec3(-0.02,0.10,1.0));
 let specular=pow(max(0.0,dot(n,half_way)),350.0);
 let slope=clamp(n.y*2.8,-1.0,1.0);
 let path=exp(-pow((screen.x-(p.cover.x-0.02))/(0.12+depth*0.32),2.0));
 let sky=mix(p.second.rgb,vec3(1.0),0.65);
 // Overlay only wave lighting. Repainting a nearly opaque base colour here
 // erased the automatic background and produced a pale horizontal boundary.
 let highlight=specular*path*select(0.085,0.055,p.scene.y>0.5);
 let shade=max(-slope,0.0)*0.065;
 let opacity=highlight+shade;
 let col=mix(p.shadow.rgb,sky,highlight/max(opacity,0.0001));
 let horizon=smoothstep(0.0,0.65,depth);
 let sides=smoothstep(0.0,0.07,screen.x)*smoothstep(0.0,0.07,1.0-screen.x);
 return vec4(col,opacity*horizon*sides);
}
