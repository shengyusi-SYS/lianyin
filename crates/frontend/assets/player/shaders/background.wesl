import bevy_pbr::render::forward_io::VertexOutput;
struct Frame {
 base:vec4<f32>, accent:vec4<f32>, second:vec4<f32>, shadow:vec4<f32>,
 scene:vec4<f32>, cover:vec4<f32>, screen:vec4<f32>,
 // glow, reserved, reserved, wave strength
 look:vec4<f32>,
 // activity, image mix, text reveal, unused
 motion:vec4<f32>,
}
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> p:Frame;
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var color_field:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2) var color_sampler:sampler;
fn hash(q:vec2<f32>)->f32 {return fract(sin(dot(q,vec2(12.9898,78.233)))*43758.5453);}
@fragment fn fragment(mesh:VertexOutput)->@location(0) vec4<f32> {
 let screen=vec2(mesh.world_position.x/p.screen.x+0.5,0.5-mesh.world_position.y/p.screen.y);
 let center=vec2(p.cover.x,1.0-p.cover.y);
 let extent=vec2(p.cover.w,p.cover.w*p.scene.w);
 let key=(screen-center-vec2(-0.08,-0.13))/extent/vec2(1.8,1.7);
 let back=(screen-center-vec2(0.16,0.12))/extent/vec2(1.7,0.95);
 let key_light=exp(-dot(key,key)*2.4);
 let back_light=exp(-dot(back,back)*2.8);
 let calm=1.0-smoothstep(0.46,0.88,screen.x)*0.65;
 var col=textureSample(color_field,color_sampler,mesh.uv).rgb;
 // Keep cover lighting separate from the cached automatic colour field.
 let air=exp(-pow((screen.y-0.58)/0.29,2.0));
 col+=vec3(0.006,0.011,0.016)*air*p.scene.y;
 col+=p.accent.rgb*key_light*p.look.x*0.30*calm;
 col+=p.second.rgb*back_light*p.look.x*0.10;
 col+=vec3((hash(mesh.position.xy)-0.5)*select(0.0015,0.00025,p.scene.y>0.5));
 return vec4(max(col,vec3(0.0)),1.0);
}
