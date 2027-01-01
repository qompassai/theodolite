// Positive control: deliberate E0308 (mismatched types).
fn main() {
    let count: u32 = "not a number";
    println!("{}", count);
}
