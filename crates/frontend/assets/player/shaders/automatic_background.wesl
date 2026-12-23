// Restore only the original full-screen cover-colour field. Sleeve halos,
// floor lighting, caustics and vignette stay with the current scene design.
  fn lyHash(p: vec2f) -> f32 {
    return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
  }

  fn lyNoise(p: vec2f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = lyHash(i);
    let b = lyHash(i + vec2f(1.0, 0.0));
    let c = lyHash(i + vec2f(0.0, 1.0));
    let d = lyHash(i + vec2f(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
  }

  fn lyFbm(start: vec2f) -> f32 {
    var p = start;
    var value = 0.0;
    var amplitude = 0.52;
    for (var i = 0; i < 5; i = i + 1) {
      value = value + amplitude * lyNoise(p);
      p = p * 2.02 + vec2f(11.7, 5.1);
      amplitude = amplitude * 0.52;
    }
    return value;
  }


fn automatic_background(
 uv:vec2<f32>, dark:f32,
 base:vec3<f32>, accent:vec3<f32>, second:vec3<f32>, shadow:vec3<f32>
)->vec3<f32> {
 // The original backdrop was cached at time zero; this field is static too.
 let p=uv*vec2(1.32,1.02);
 let q=vec2(lyFbm(p*1.1+vec2(0.0,0.1)),lyFbm(p+vec2(2.7,0.0)));
 let r=vec2(lyFbm(p*1.7+q*1.45+vec2(1.3,4.2)),lyFbm(p*1.45-q*0.85+vec2(7.1,0.0)));
 let damp=mix(1.0,0.26,dark);
 let tide=smoothstep(-0.2,1.12,0.32+q.x*1.2+r.y*0.55-uv.y*0.18);
 var col=mix(base,accent,tide*(0.20+dark*0.17)*damp);
 col=mix(col,second,smoothstep(0.1,0.94,r.x*0.75+r.y*0.48)*(0.11+dark*0.05)*damp);
 return mix(col,shadow,dark*0.72);
}
