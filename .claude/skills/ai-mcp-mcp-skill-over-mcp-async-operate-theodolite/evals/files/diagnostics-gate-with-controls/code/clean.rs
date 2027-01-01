// Known-clean control: must read zero diagnostics in the same session.
fn add(a: u32, b: u32) -> u32 {
    a + b
}

fn main() {
    println!("{}", add(1, 2));
}
