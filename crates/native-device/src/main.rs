#[cfg(all(windows, target_arch = "x86"))]
mod native;

#[cfg(all(windows, target_arch = "x86"))]
fn main() {
    native::run();
}

#[cfg(not(all(windows, target_arch = "x86")))]
fn main() {
    eprintln!("vmrc-native-device-helper requires 32-bit Windows");
    std::process::exit(2);
}
