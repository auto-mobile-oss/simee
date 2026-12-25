
#[test]
#[ignore = "a measurement, on Linux"]
fn sizes_of_blocks() {
    let file = std::fs::read("/lib/x86_64-linux-gnu/libc.so.6").expect("a C library");
    for (name, key) in [("user", super::user()), ("kernel", super::kernel())] {
        for number in [7, 100_000] {
            let (mut n, mut all, mut placed, mut unit) = (0u64, 0u64, 0u64, Unit::default());
            blocks(text(&file), |k, page| {
                let k = Key { pc: key.pc & !4095 | k.pc & 4095, ..key };
                if generate(HostCpu::default(), &Model::ANDROID, &k, Some(number), page, &mut unit).is_err() {
                    return decode(&Model::EVERY, Mode::Bits64, page, k.pc).map_or(1, |i| i.len());
                }
                n += 1;
                all += unit.code.len() as u64;
                placed += (unit.code.len() as u64).next_multiple_of(16);
                unit.source_len.into()
            });
            println!("SIZE {name}, number {number}: {n} blocks, {:.2} bytes each, {:.2} with what aligns the next", all as f64 / n as f64, placed as f64 / n as f64);
        }
    }
}
