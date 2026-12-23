import bevy_pbr::render::forward_io::VertexOutput;
struct Frame {
 base:vec4<f32>, accent:vec4<f32>, second:vec4<f32>, shadow:vec4<f32>,
 scene:vec4<f32>, cover:vec4<f32>, screen:vec4<f32>,
 look:vec4<f32>, motion:vec4<f32>,
}
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> p:Frame;

@group(constants::MATERIAL_BIND_GROUP) @binding(1) var cover:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2) var cover_sampler:sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(3) var normal_map:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(4) var normal_sampler:sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(5) var words:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(6) var words_sampler:sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(7) var alternate:texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(8) var alternate_sampler:sampler;
fn reflected(uv:vec2<f32>)->vec3<f32> {
 if(p.motion.y>=1.0){return textureSampleLevel(alternate,alternate_sampler,vec2(uv.x,1.0-uv.y),0.0).rgb;}
 if(p.motion.y<=0.0){return textureSampleLevel(cover,cover_sampler,vec2(uv.x,1.0-uv.y),0.0).rgb;}
 return mix(textureSampleLevel(cover,cover_sampler,vec2(uv.x,1.0-uv.y),0.0).rgb,textureSampleLevel(alternate,alternate_sampler,vec2(uv.x,1.0-uv.y),0.0).rgb,p.motion.y);
}
@fragment fn fragment(mesh:VertexOutput)->@location(0) vec4<f32> {
 let down=mesh.uv;
 let uv=vec2(down.x,1.0-down.y);
 // Same two normal fields and trapezoid UVs as the reference SeaReflection.
 let t=p.scene.x;
 let a=textureSampleLevel(normal_map,normal_sampler,uv*2.8+vec2(t*0.012,t*0.008),0.0).rgb;
 let b=textureSampleLevel(normal_map,normal_sampler,uv*6.4-vec2(t*0.006,t*0.011),0.0).rgb;
 let normal=normalize(vec3((a.xy-0.5)*2.0,1.0));
 let reflectance=pow(1.0-clamp(normal.z,0.0,1.0),5.0)*0.55+0.48;
 let reflection_uv=down+normal.xy*((b.y-0.5)*0.09+0.028);
 let color=(reflected(reflection_uv+vec2(0.006,0.003))+reflected(reflection_uv-vec2(0.006,0.003))+reflected(reflection_uv+vec2(0.003,-0.006))+reflected(reflection_uv-vec2(0.003,-0.006)))*0.25;
 let refraction=p.base.rgb*select(1.0,0.55,p.scene.y>0.5)+p.accent.rgb*0.06;
 let light=normalize(vec3(-0.36,0.52,0.78));
 let specular=pow(clamp(dot(normal,light),0.0,1.0),46.0);
 let water=mix(refraction,color*select(1.0,0.55,p.scene.y>0.5),reflectance)+vec3(1.0,0.88,0.78)*specular*select(0.72,0.55,p.scene.y>0.5);
 let text_uv=down+normal.xy*((b.y-0.5)*0.018+0.006);
 let text=textureSampleLevel(words,words_sampler,vec2(text_uv.x,1.0-text_uv.y),0.0);
 let text_alpha=text.a*0.80;
 // The glyph RT is premultiplied; return straight alpha to Material::Blend.
 let text_rgb=text.rgb/max(text.a,0.0001);
 let water_text=mix(water,text_rgb,text_alpha);
 // Start the perimeter fade higher and spread it over a wider band.
 // Keep the interior colour/opacity and the separate glyph reflection intact.
 let sides=smoothstep(0.0,0.20,down.x)*smoothstep(0.0,0.20,1.0-down.x);
 let base_alpha=smoothstep(0.28,0.84,down.y)*sides*select(0.40,0.30,p.scene.y>0.5);
 return vec4(water_text,clamp(base_alpha+text_alpha*0.28,0.0,0.84));
}
