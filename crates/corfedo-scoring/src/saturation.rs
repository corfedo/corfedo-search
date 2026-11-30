pub fn saturate(tf: u32, k: f32) -> f32 {
    let tf_f = tf as f32;
    if tf == 0 || !k.is_finite() || k <= 0.0 {
        0.0
    } else {
        tf_f / (tf_f + k)
    }
}
