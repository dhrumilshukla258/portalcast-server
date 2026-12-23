//! Math functions whose last digit differs between JavaScript and Rust's standard library, as V8
//! computes them (its ieee754 code, from FreeBSD's msun).

/// Math.log2 for a positive, normal number.
pub fn log2(x: f64) -> f64 {
    const LG: [u64; 7] = [
        0x3FE5_5555_5555_5593,
        0x3FD9_9999_9997_FA04,
        0x3FD2_4924_9422_9359,
        0x3FCC_71C5_1D8E_78AF,
        0x3FC7_4664_96CB_03DE,
        0x3FC3_9A09_D078_C69F,
        0x3FC2_F112_DF3E_5244,
    ];
    let lg = |i: usize| f64::from_bits(LG[i - 1]);
    let inv_ln2_hi = f64::from_bits(0x3FF7_1547_6520_0000);
    let inv_ln2_lo = f64::from_bits(0x3DE7_05FC_2EEF_A200);
    if x == 1.0 {
        return 0.0;
    }
    let bits = x.to_bits();
    let high = (bits >> 32) as u32;
    let mantissa = high & 0x000F_FFFF;
    let carry = (mantissa + 0x95F64) & 0x0010_0000;
    let k = (high >> 20) as i32 - 1023 + (carry >> 20) as i32;
    let scaled = (u64::from(mantissa | (carry ^ 0x3FF0_0000)) << 32) | (bits & 0xFFFF_FFFF);
    let f = f64::from_bits(scaled) - 1.0;
    let half_square = 0.5 * f * f;
    let s = f / (2.0 + f);
    let z = s * s;
    let w = z * z;
    let t1 = w * (lg(2) + w * (lg(4) + w * lg(6)));
    let t2 = z * (lg(1) + w * (lg(3) + w * (lg(5) + w * lg(7))));
    let r = s * (half_square + (t2 + t1));
    let hi = f64::from_bits((f - half_square).to_bits() & 0xFFFF_FFFF_0000_0000);
    let lo = (f - hi) - half_square + r;
    let value_hi = hi * inv_ln2_hi;
    let mut value_lo = (lo + hi) * inv_ln2_lo + lo * inv_ln2_hi;
    let y = f64::from(k);
    let sum = y + value_hi;
    value_lo += (y - sum) + value_hi;
    value_lo + sum
}

#[cfg(test)]
mod tests {
    #[test]
    fn exact_powers_and_a_value_the_standard_library_rounds_otherwise() {
        for k in 0..52 {
            assert_eq!(
                super::log2(f64::from_bits(u64::from(1023u32 + k) << 52)),
                f64::from(k)
            );
        }
        assert_eq!(super::log2(5755.0).to_bits(), 4_623_221_200_862_882_010);
    }
}
