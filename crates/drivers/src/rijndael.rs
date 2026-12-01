//! Rijndael with a variable block size (4 to 8 words). AES is the 4-word case; E3/DC's RSCP
//! uses 8-word (256-bit) blocks with a 256-bit key.

const SBOX: [u8; 256] = {
    // Computed at compile time from the multiplicative inverse and the affine map.
    let mut s = [0u8; 256];
    let mut p: u8 = 1;
    let mut q: u8 = 1;
    loop {
        // p * 3
        p = p ^ (p << 1) ^ if p & 0x80 != 0 { 0x1B } else { 0 };
        // q / 3
        q ^= q << 1;
        q ^= q << 2;
        q ^= q << 4;
        if q & 0x80 != 0 {
            q ^= 0x09;
        }
        let x = q ^ q.rotate_left(1) ^ q.rotate_left(2) ^ q.rotate_left(3) ^ q.rotate_left(4);
        s[p as usize] = x ^ 0x63;
        if p == 1 {
            break;
        }
    }
    s[0] = 0x63;
    s
};

const INV_SBOX: [u8; 256] = {
    let mut inv = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        inv[SBOX[i] as usize] = i as u8;
        i += 1;
    }
    inv
};

fn xtime(x: u8) -> u8 {
    (x << 1) ^ if x & 0x80 != 0 { 0x1B } else { 0 }
}

fn mul(mut a: u8, mut b: u8) -> u8 {
    let mut r = 0;
    while b != 0 {
        if b & 1 != 0 {
            r ^= a;
        }
        a = xtime(a);
        b >>= 1;
    }
    r
}

pub struct Rijndael {
    nb: usize,
    nr: usize,
    w: Vec<[u8; 4]>,
}

impl Rijndael {
    /// `key` of 16, 24 or 32 bytes; `block` size in bytes (16 to 32, multiple of 4).
    pub fn new(key: &[u8], block: usize) -> Self {
        let nk = key.len() / 4;
        let nb = block / 4;
        let nr = nk.max(nb) + 6;
        let total = nb * (nr + 1);
        let mut w: Vec<[u8; 4]> = key.chunks(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
        let mut rcon: u8 = 1;
        for i in nk..total {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t = [
                    SBOX[t[1] as usize],
                    SBOX[t[2] as usize],
                    SBOX[t[3] as usize],
                    SBOX[t[0] as usize],
                ];
                t[0] ^= rcon;
                rcon = xtime(rcon);
            } else if nk > 6 && i % nk == 4 {
                t = t.map(|b| SBOX[b as usize]);
            }
            let p = w[i - nk];
            w.push([p[0] ^ t[0], p[1] ^ t[1], p[2] ^ t[2], p[3] ^ t[3]]);
        }
        Self { nb, nr, w }
    }

    /// Row shift offsets for the block size.
    fn shifts(&self) -> [usize; 4] {
        match self.nb {
            8 => [0, 1, 3, 4],
            7 => [0, 1, 2, 4],
            _ => [0, 1, 2, 3],
        }
    }

    fn add_key(&self, s: &mut [u8], round: usize) {
        for c in 0..self.nb {
            for r in 0..4 {
                s[c * 4 + r] ^= self.w[round * self.nb + c][r];
            }
        }
    }

    pub fn encrypt_block(&self, s: &mut [u8]) {
        let nb = self.nb;
        let sh = self.shifts();
        self.add_key(s, 0);
        for round in 1..=self.nr {
            for b in s.iter_mut() {
                *b = SBOX[*b as usize];
            }
            let t = s.to_vec();
            for r in 1..4 {
                for c in 0..nb {
                    s[c * 4 + r] = t[((c + sh[r]) % nb) * 4 + r];
                }
            }
            if round != self.nr {
                for c in 0..nb {
                    let a = [s[c * 4], s[c * 4 + 1], s[c * 4 + 2], s[c * 4 + 3]];
                    s[c * 4] = mul(a[0], 2) ^ mul(a[1], 3) ^ a[2] ^ a[3];
                    s[c * 4 + 1] = a[0] ^ mul(a[1], 2) ^ mul(a[2], 3) ^ a[3];
                    s[c * 4 + 2] = a[0] ^ a[1] ^ mul(a[2], 2) ^ mul(a[3], 3);
                    s[c * 4 + 3] = mul(a[0], 3) ^ a[1] ^ a[2] ^ mul(a[3], 2);
                }
            }
            self.add_key(s, round);
        }
    }

    pub fn decrypt_block(&self, s: &mut [u8]) {
        let nb = self.nb;
        let sh = self.shifts();
        self.add_key(s, self.nr);
        for round in (0..self.nr).rev() {
            let t = s.to_vec();
            for r in 1..4 {
                for c in 0..nb {
                    s[((c + sh[r]) % nb) * 4 + r] = t[c * 4 + r];
                }
            }
            for b in s.iter_mut() {
                *b = INV_SBOX[*b as usize];
            }
            self.add_key(s, round);
            if round != 0 {
                for c in 0..nb {
                    let a = [s[c * 4], s[c * 4 + 1], s[c * 4 + 2], s[c * 4 + 3]];
                    s[c * 4] = mul(a[0], 14) ^ mul(a[1], 11) ^ mul(a[2], 13) ^ mul(a[3], 9);
                    s[c * 4 + 1] = mul(a[0], 9) ^ mul(a[1], 14) ^ mul(a[2], 11) ^ mul(a[3], 13);
                    s[c * 4 + 2] = mul(a[0], 13) ^ mul(a[1], 9) ^ mul(a[2], 14) ^ mul(a[3], 11);
                    s[c * 4 + 3] = mul(a[0], 11) ^ mul(a[1], 13) ^ mul(a[2], 9) ^ mul(a[3], 14);
                }
            }
        }
    }
}

/// CBC over a stream of blocks; the chaining value carries on between calls.
pub struct Cbc {
    cipher: Rijndael,
    iv: Vec<u8>,
}

impl Cbc {
    pub fn new(cipher: Rijndael, iv: &[u8]) -> Self {
        Self {
            cipher,
            iv: iv.to_vec(),
        }
    }

    pub fn encrypt(&mut self, data: &mut [u8]) {
        let n = self.iv.len();
        for b in data.chunks_mut(n) {
            for (x, v) in b.iter_mut().zip(&self.iv) {
                *x ^= v;
            }
            self.cipher.encrypt_block(b);
            self.iv.copy_from_slice(b);
        }
    }

    pub fn decrypt(&mut self, data: &mut [u8]) {
        let n = self.iv.len();
        for b in data.chunks_mut(n) {
            let c = b.to_vec();
            self.cipher.decrypt_block(b);
            for (x, v) in b.iter_mut().zip(&self.iv) {
                *x ^= v;
            }
            self.iv = c;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn sbox_corners() {
        assert_eq!(
            (SBOX[0], SBOX[1], SBOX[0x53], SBOX[0xff]),
            (0x63, 0x7c, 0xed, 0x16)
        );
    }

    #[test]
    fn aes_fips197_vectors() {
        // FIPS-197 appendix C.1 (AES-128) and C.3 (AES-256).
        let pt = hex("00112233445566778899aabbccddeeff");
        for (key, ct) in [
            (
                "000102030405060708090a0b0c0d0e0f",
                "69c4e0d86a7b0430d8cdb78070b4c55a",
            ),
            (
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                "8ea2b7ca516745bfeafc49904b496089",
            ),
        ] {
            let c = Rijndael::new(&hex(key), 16);
            let mut b = pt.clone();
            c.encrypt_block(&mut b);
            assert_eq!(b, hex(ct));
            c.decrypt_block(&mut b);
            assert_eq!(b, pt);
        }
    }

    #[test]
    fn rijndael_256_round_trip_and_chaining() {
        let key = [0xAAu8; 32];
        let mut a = Cbc::new(Rijndael::new(&key, 32), &[0xFF; 32]);
        let mut b = Cbc::new(Rijndael::new(&key, 32), &[0xFF; 32]);
        for msg in [vec![1u8; 64], vec![2u8; 32]] {
            let mut d = msg.clone();
            a.encrypt(&mut d);
            assert_ne!(d, msg);
            b.decrypt(&mut d);
            assert_eq!(d, msg);
        }
    }
}
