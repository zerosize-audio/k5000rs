//! Runs one captured effect program on its own: `dsp_block <pram+cram.bin> <in.f32 stereo> <out.f32> [start in_l in_r out_l out_r]`.
use k5000_rs::mn19412::{Mn19412, StereoPorts};
use std::{env, fs};

fn main() {
    let a: Vec<String> = env::args().collect();
    let img = fs::read(&a[1]).expect("program image");
    let mut dsp = Mn19412::default();
    let mut program = [0; 512];
    for (w, b) in program.iter_mut().zip(img[..2048].as_chunks::<4>().0) {
        *w = u32::from_le_bytes(*b);
    }
    dsp.load_program(&program);
    for (c, b) in dsp.cram.iter_mut().zip(img[2048..].as_chunks::<2>().0) {
        *c = i16::from_le_bytes(*b);
    }
    let start = a
        .get(4)
        .map_or(0x60, |s| usize::from_str_radix(s, 16).expect("hex"));
    let n = |i: usize, d: u8| {
        a.get(i)
            .map_or(d, |s| u8::from_str_radix(s, 16).expect("hex"))
    };
    let (il, ir, ol, or) = (n(5, 2), n(6, 6), n(7, 9), n(8, 0xb));
    let input = fs::read(&a[2]).expect("input");
    let mut out = Vec::with_capacity(input.len());
    let f = |b: &[u8]| f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    for s in input.as_chunks::<8>().0 {
        dsp.write(il, (f(&s[..4]) * 8_388_607.0) as i32);
        dsp.write(ir, (f(&s[4..]) * 8_388_607.0) as i32);
        dsp.run(start, usize::MAX, &mut StereoPorts::default());
        for x in [ol, or] {
            out.extend_from_slice(&(dsp.read(x) as f32 / 8_388_608.0).to_le_bytes());
        }
        dsp.next_sample();
    }
    fs::write(&a[3], out).expect("output");
    eprintln!("unknown {:x?}", dsp.unknown);
    eprintln!("cram {:x?}", &dsp.cram[..128]);
}
