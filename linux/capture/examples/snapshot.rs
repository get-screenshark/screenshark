//! Saves one picture of part of the desktop (GNOME), as the area picker takes it:
//! `snapshot X Y W H out.ppm`.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [x, y, w, h] = [0, 1, 2, 3].map(|i| a[i].parse::<i32>().unwrap_or(0));
    let mut still = screenshark_capture_linux::snapshot(x, y, w, h)?;
    let alpha: Vec<u8> = still.bytes.iter().skip(3).step_by(4).take(5).copied().collect();
    let sum: u64 = still.bytes.iter().map(|&b| u64::from(b)).sum();
    println!("{}×{}, first alphas {alpha:?}, mean byte {}", still.width, still.height, sum / still.bytes.len() as u64);
    let mut ppm = format!("P6\n{} {}\n255\n", still.width, still.height).into_bytes();
    for px in still.bytes.as_chunks_mut::<4>().0 {
        ppm.extend([px[2], px[1], px[0]]);
    }
    std::fs::write(&a[4], ppm)?;
    Ok(())
}
