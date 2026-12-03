//! Manual, comparable CopyRect workload: cargo test -p mks --test copy_rect_perf -- --ignored --nocapture
use mks::consts::enc;
use mks::decode::{decode_rect_body, Framebuffer, Rect};
use std::hint::black_box;
use std::time::Instant;

#[test]
#[ignore = "manual performance measurement, not a timing assertion"]
fn small_copy_rect_on_1080p_framebuffer() {
    let mut fb = Framebuffer::new(1920, 1080, "benchmark".into());
    let rect = Rect {
        x: 100,
        y: 100,
        w: 64,
        h: 64,
    };
    let start = Instant::now();
    for _ in 0..500 {
        black_box(
            decode_rect_body(
                black_box(&mut fb),
                black_box(rect),
                enc::COPY_RECT,
                black_box(&[0, 0, 0, 0]),
                None,
            )
            .unwrap(),
        );
    }
    println!(
        "500 CopyRect updates of 64x64 within 1920x1080: {:.3} ms",
        start.elapsed().as_secs_f64() * 1000.0
    );
}
