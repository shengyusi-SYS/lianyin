// Surface lighting only; artwork and glyph reflections keep their own mapping.
// Near ripples expand; distant ripples compress toward the horizon.
fn water_depth(screen:vec2<f32>)->f32 {
 return clamp((screen.y-0.58)/0.42,0.0,1.0);
}
fn surface_normal(image:texture_2d<f32>,image_sampler:sampler,screen:vec2<f32>,aspect:f32,time:f32,strength:f32)->vec3<f32> {
 let depth=water_depth(screen);
 let q=vec2((screen.x-0.5)*aspect,0.42)/(depth+0.28);
 // Stretch the existing normal texture into broken, horizontal wavelets.
 // Two drifting samples retain irregular crests without procedural FBM loops.
 let a=textureSampleLevel(image,image_sampler,q*vec2(1.2,6.5)+vec2(time*0.018,-time*0.030),0.0).xy*2.0-1.0;
 let b=textureSampleLevel(image,image_sampler,q*vec2(2.4,11.5)+vec2(-time*0.012,time*0.022),0.0).xy*2.0-1.0;
 let swell=sin(q.y*3.4+q.x*0.55-time*0.22)*0.045;
 return normalize(vec3((a+b*0.28+vec2(0.0,swell))*vec2(0.24,0.55)*strength,1.0));
}
