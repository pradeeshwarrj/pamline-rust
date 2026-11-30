//! R's default random numbers, for `withr::with_seed(seed, sample.int(n, k))`:
//! `set.seed` (Mersenne Twister, initial scrambling), `unif_rand`, and
//! `sample.int` without replacement with R >= 3.6's rejection sampling.

const N: usize = 624;
const M: usize = 397;

pub struct RRng {
    mt: [u32; N],
    mti: usize,
}

impl RRng {
    /// `set.seed(seed)` with kind Mersenne-Twister.
    pub fn new(seed: i32) -> RRng {
        let mut s = seed as u32;
        for _ in 0..50 {
            s = s.wrapping_mul(69069).wrapping_add(1);
        }
        // i_seed[0] is mti (fixed up to N), i_seed[1..=624] the state
        s = s.wrapping_mul(69069).wrapping_add(1);
        let mut mt = [0u32; N];
        for v in mt.iter_mut() {
            s = s.wrapping_mul(69069).wrapping_add(1);
            *v = s;
        }
        RRng { mt, mti: N }
    }

    fn genrand(&mut self) -> f64 {
        const UPPER: u32 = 0x8000_0000;
        const LOWER: u32 = 0x7fff_ffff;
        const MAG01: [u32; 2] = [0, 0x9908_b0df];
        if self.mti >= N {
            let mt = &mut self.mt;
            for kk in 0..N - M {
                let y = (mt[kk] & UPPER) | (mt[kk + 1] & LOWER);
                mt[kk] = mt[kk + M] ^ (y >> 1) ^ MAG01[(y & 1) as usize];
            }
            for kk in N - M..N - 1 {
                let y = (mt[kk] & UPPER) | (mt[kk + 1] & LOWER);
                mt[kk] = mt[kk + M - N] ^ (y >> 1) ^ MAG01[(y & 1) as usize];
            }
            let y = (mt[N - 1] & UPPER) | (mt[0] & LOWER);
            mt[N - 1] = mt[M - 1] ^ (y >> 1) ^ MAG01[(y & 1) as usize];
            self.mti = 0;
        }
        let mut y = self.mt[self.mti];
        self.mti += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y as f64 * 2.328_306_436_538_696_3e-10
    }

    /// `unif_rand()`: in (0, 1).
    pub fn unif_rand(&mut self) -> f64 {
        const I2_32M1: f64 = 2.328_306_437_080_797e-10;
        let v = self.genrand();
        if v <= 0.0 {
            0.5 * I2_32M1
        } else if 1.0 - v <= 0.0 {
            1.0 - 0.5 * I2_32M1
        } else {
            v
        }
    }

    fn rbits(&mut self, bits: u32) -> f64 {
        let mut v: i64 = 0;
        let mut n = 0;
        while n <= bits {
            let v1 = (self.unif_rand() * 65536.0).floor() as i64;
            v = 65536 * v + v1;
            n += 16;
        }
        (v & ((1i64 << bits) - 1)) as f64
    }

    /// `R_unif_index(dn)` (sample.kind "Rejection").
    fn unif_index(&mut self, dn: f64) -> f64 {
        if dn <= 0.0 {
            return 0.0;
        }
        let bits = dn.log2().ceil() as u32;
        loop {
            let dv = self.rbits(bits);
            if dn > dv {
                return dv;
            }
        }
    }

    /// `sample.int(n, k)` without replacement: 1-based.
    pub fn sample_int(&mut self, n: usize, k: usize) -> Vec<usize> {
        let mut x: Vec<usize> = (0..n).collect();
        let mut left = n;
        let mut out = Vec::with_capacity(k);
        for _ in 0..k.min(n) {
            let j = self.unif_index(left as f64) as usize;
            out.push(x[j] + 1);
            left -= 1;
            x[j] = x[left];
        }
        out
    }
}

/// `withr::with_seed(seed, sample.int(n, k))`.
pub fn sample_int(seed: i32, n: usize, k: usize) -> Vec<usize> {
    RRng::new(seed).sample_int(n, k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_r() {
        // R 4.x: withr::with_seed(1L, sample.int(n, min(5, n)))
        let cases: [(usize, [usize; 5]); 12] = [
            (5, [1, 4, 3, 5, 2]),
            (7, [1, 4, 7, 2, 5]),
            (8, [1, 4, 8, 2, 6]),
            (9, [9, 4, 7, 1, 2]),
            (16, [9, 4, 7, 1, 2]),
            (17, [4, 7, 1, 2, 13]),
            (60, [57, 4, 39, 1, 34]),
            (256, [249, 68, 167, 129, 162]),
            (257, [167, 129, 162, 253, 215]),
            (4700, [1017, 2177, 1533, 4567, 2347]),
            (65537, [24388, 59521, 58877, 43307, 4050]),
            (100_000, [24388, 59521, 43307, 69586, 11571]),
        ];
        for (n, want) in cases {
            assert_eq!(sample_int(1, n, 5), want.to_vec(), "n = {n}");
        }
        assert_eq!(sample_int(1, 1, 1), vec![1]);
        assert_eq!(sample_int(1, 2, 2), vec![1, 2]);
        assert_eq!(sample_int(1, 6, 6), vec![1, 4, 3, 6, 2, 5]);
        assert_eq!(
            sample_int(1, 50, 40),
            vec![
                4, 39, 1, 34, 23, 43, 14, 18, 33, 21, 41, 10, 7, 9, 15, 40, 25, 47, 12, 36, 48, 20, 3, 6, 49, 26, 27, 31, 29, 22, 32, 24,
                8, 35, 37, 38, 45, 19, 42, 46
            ]
        );
    }
}
