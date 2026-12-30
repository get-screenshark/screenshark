//! Prints what recording needs and whether it's available: `permissions`.

fn main() {
    println!("{:?}", screenshark_capture_linux::permissions::check());
}
