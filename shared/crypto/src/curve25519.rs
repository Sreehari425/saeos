//! X25519 (RFC 7748) and pure Ed25519 (RFC 8032) over 2^255 - 19.
use super::{Secret, equal, sha512, wipe};

const MASK: u64 = (1 << 51) - 1;
const PRIME: [u64; 5] = [MASK - 18, MASK, MASK, MASK, MASK];

#[derive(Clone, Copy)]
struct Field([u64; 5]);

impl Field {
    const ZERO: Self = Self([0; 5]);
    const ONE: Self = Self([1, 0, 0, 0, 0]);
    const D: Self = Self([
        929955233495203,
        466365720129213,
        1662059464998953,
        2033849074728123,
        1442794654840575,
    ]);
    const SQRT_M1: Self = Self([
        1718705420411056,
        234908883556509,
        2233514472574048,
        2117202627021982,
        765476049583133,
    ]);

    fn from_bytes(bytes: &[u8; 32]) -> Self {
        let mut limbs = [0; 5];
        for bit in 0..255 {
            limbs[bit / 51] |= u64::from(bytes[bit / 8] >> (bit % 8) & 1) << (bit % 51);
        }
        Self(limbs)
    }

    fn reduce(mut limbs: [u128; 5]) -> Self {
        // Reduce 2^255 to 19. Fixed passes cover the largest product input.
        for _ in 0..4 {
            for i in 0..4 {
                limbs[i + 1] += limbs[i] >> 51;
                limbs[i] &= u128::from(MASK);
            }
            limbs[0] += 19 * (limbs[4] >> 51);
            limbs[4] &= u128::from(MASK);
        }
        Self(limbs.map(|limb| limb as u64))
    }

    fn bytes(self) -> [u8; 32] {
        let mut difference = [0; 5];
        let mut borrow = 0;
        for i in 0..5 {
            let word = self.0[i].wrapping_sub(PRIME[i] + borrow);
            difference[i] = word & MASK;
            borrow = word >> 63;
        }
        let limbs = Self::select(Self(difference), self, borrow).0;
        let mut bytes = [0; 32];
        for bit in 0..255 {
            bytes[bit / 8] |= ((limbs[bit / 51] >> (bit % 51) & 1) as u8) << (bit % 8);
        }
        bytes
    }

    fn add(self, other: Self) -> Self {
        Self::reduce(core::array::from_fn(|i| u128::from(self.0[i] + other.0[i])))
    }

    fn sub(self, other: Self) -> Self {
        Self::reduce(core::array::from_fn(|i| {
            u128::from(self.0[i] + 2 * PRIME[i] - other.0[i])
        }))
    }

    fn mul(self, other: Self) -> Self {
        let mut product = [0; 5];
        for i in 0..5 {
            for j in 0..5 {
                let term = u128::from(self.0[i]) * u128::from(other.0[j]);
                if i + j < 5 {
                    product[i + j] += term;
                } else {
                    product[i + j - 5] += 19 * term;
                }
            }
        }
        Self::reduce(product)
    }

    fn square(self) -> Self {
        self.mul(self)
    }

    fn pow(self, exponent: &[u8; 32]) -> Self {
        let mut result = Self::ONE;
        for bit in (0..255).rev() {
            result = result.square();
            // Both exponent call sites use public constants.
            if exponent[bit / 8] >> (bit % 8) & 1 != 0 {
                result = result.mul(self);
            }
        }
        result
    }

    fn inverse(self) -> Self {
        let mut exponent = [0xff; 32];
        exponent[0] = 0xeb;
        exponent[31] = 0x7f;
        self.pow(&exponent)
    }

    fn select(first: Self, second: Self, bit: u64) -> Self {
        let mask = core::hint::black_box(0u64.wrapping_sub(bit));
        Self(core::array::from_fn(|i| {
            first.0[i] ^ ((first.0[i] ^ second.0[i]) & mask)
        }))
    }

    fn same(self, other: Self) -> bool {
        equal(&self.bytes(), &other.bytes())
    }
}

pub fn x25519(scalar: &[u8; 32], coordinate: &[u8; 32]) -> Option<[u8; 32]> {
    let mut k = Secret(*scalar);
    k.0[0] &= 248;
    k.0[31] = (k.0[31] & 127) | 64;
    let u = Field::from_bytes(coordinate);
    let mut x2 = Field::ONE;
    let mut z2 = Field::ZERO;
    let mut x3 = u;
    let mut z3 = Field::ONE;
    let mut swap = 0;
    for i in (0..255).rev() {
        let bit = u64::from(k.0[i / 8] >> (i % 8) & 1);
        (x2, x3) = (
            Field::select(x2, x3, swap ^ bit),
            Field::select(x3, x2, swap ^ bit),
        );
        (z2, z3) = (
            Field::select(z2, z3, swap ^ bit),
            Field::select(z3, z2, swap ^ bit),
        );
        swap = bit;
        let a = x2.add(z2);
        let aa = a.square();
        let b = x2.sub(z2);
        let bb = b.square();
        let e = aa.sub(bb);
        let da = x3.sub(z3).mul(a);
        let cb = x3.add(z3).mul(b);
        x3 = da.add(cb).square();
        z3 = u.mul(da.sub(cb).square());
        x2 = aa.mul(bb);
        z2 = e.mul(aa.add(e.mul(Field([121665, 0, 0, 0, 0]))));
    }
    let result = Field::select(x2, x3, swap)
        .mul(Field::select(z2, z3, swap).inverse())
        .bytes();
    for field in [&mut x2, &mut x3, &mut z2, &mut z3] {
        wipe(&mut field.0);
    }
    (!equal(&result, &[0; 32])).then_some(result)
}

pub fn x25519_public(scalar: &[u8; 32]) -> [u8; 32] {
    let mut base = [0; 32];
    base[0] = 9;
    x25519(scalar, &base).expect("X25519 base point has large order")
}

#[derive(Clone, Copy)]
struct Point {
    x: Field,
    y: Field,
    z: Field,
    t: Field,
}

impl Point {
    const IDENTITY: Self = Self {
        x: Field::ZERO,
        y: Field::ONE,
        z: Field::ONE,
        t: Field::ZERO,
    };
    const BASE: Self = Self {
        x: Field([
            1738742601995546,
            1146398526822698,
            2070867633025821,
            562264141797630,
            587772402128613,
        ]),
        y: Field([
            1801439850948184,
            1351079888211148,
            450359962737049,
            900719925474099,
            1801439850948198,
        ]),
        z: Field::ONE,
        t: Field([
            1841354044333475,
            16398895984059,
            755974180946558,
            900171276175154,
            1821297809914039,
        ]),
    };

    fn unpack(mut encoded: [u8; 32]) -> Option<Self> {
        let sign = encoded[31] >> 7;
        encoded[31] &= 127;
        let y = Field::from_bytes(&encoded);
        if !equal(&y.bytes(), &encoded) {
            return None;
        }
        let yy = y.square();
        let square = yy
            .sub(Field::ONE)
            .mul(Field::D.mul(yy).add(Field::ONE).inverse());
        let mut exponent = [0xff; 32];
        exponent[0] = 0xfe;
        exponent[31] = 0x0f;
        let mut x = square.pow(&exponent);
        if !x.square().same(square) {
            x = x.mul(Field::SQRT_M1);
        }
        if !x.square().same(square) || (sign == 1 && x.same(Field::ZERO)) {
            return None;
        }
        x = Field::select(x, Field::ZERO.sub(x), u64::from((x.bytes()[0] & 1) ^ sign));
        Some(Self {
            x,
            y,
            z: Field::ONE,
            t: x.mul(y),
        })
    }

    fn pack(self) -> [u8; 32] {
        let inverse = self.z.inverse();
        let mut bytes = self.y.mul(inverse).bytes();
        bytes[31] |= (self.x.mul(inverse).bytes()[0] & 1) << 7;
        bytes
    }

    fn select(a: Self, b: Self, bit: u64) -> Self {
        Self {
            x: Field::select(a.x, b.x, bit),
            y: Field::select(a.y, b.y, bit),
            z: Field::select(a.z, b.z, bit),
            t: Field::select(a.t, b.t, bit),
        }
    }

    fn add(self, other: Self) -> Self {
        let a = self.y.sub(self.x).mul(other.y.sub(other.x));
        let b = self.y.add(self.x).mul(other.y.add(other.x));
        let c = self.t.mul(other.t).mul(Field::D.add(Field::D));
        let zz = self.z.mul(other.z);
        let d = zz.add(zz);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            z: f.mul(g),
            t: e.mul(h),
        }
    }

    fn multiply(self, scalar: &Scalar) -> Self {
        let mut point = Self::IDENTITY;
        for bit in (0..256).rev() {
            point = point.add(point);
            point = Self::select(point, point.add(self), scalar.bit(bit));
        }
        point
    }

    fn identity(self) -> bool {
        self.x.same(Field::ZERO) && self.y.same(self.z)
    }
}

struct Scalar([u64; 4]);

impl Scalar {
    const L: Self = Self([
        0x5812631a5cf5d3ed,
        0x14def9dea2f79cd6,
        0,
        0x1000000000000000,
    ]);

    fn bit(&self, index: usize) -> u64 {
        self.0[index / 64] >> (index % 64) & 1
    }

    fn reduced(bytes: &[u8]) -> Self {
        let mut value = Self([0; 4]);
        for index in (0..bytes.len() * 8).rev() {
            let mut carry = u64::from(bytes[index / 8] >> (index % 8) & 1);
            for limb in &mut value.0 {
                let next = *limb >> 63;
                *limb = (*limb << 1) | carry;
                carry = next;
            }
            value.reduce_once();
        }
        value
    }

    fn reduce_once(&mut self) {
        let mut diff = [0; 4];
        let mut borrow = false;
        for ((difference, &left), right) in diff.iter_mut().zip(&self.0).zip(Self::L.0) {
            (*difference, borrow) = left.borrowing_sub(right, borrow);
        }
        let mask = core::hint::black_box(0u64.wrapping_sub(u64::from(!borrow)));
        for (limb, difference) in self.0.iter_mut().zip(&diff) {
            *limb ^= (*limb ^ difference) & mask;
        }
        wipe(&mut diff);
    }

    fn add(&self, other: &Self) -> Self {
        let mut result = Self([0; 4]);
        let mut carry = false;
        for ((out, &a), &b) in result.0.iter_mut().zip(&self.0).zip(&other.0) {
            (*out, carry) = a.carrying_add(b, carry);
        }
        result.reduce_once();
        result
    }

    fn mul_add(&self, other: &Self, addition: &Self) -> Self {
        let mut value = Self([0; 4]);
        for i in (0..256).rev() {
            value = value.add(&value);
            let mask = core::hint::black_box(0u64.wrapping_sub(other.bit(i)));
            let term = Self(self.0.map(|limb| limb & mask));
            value = value.add(&term);
        }
        value.add(addition)
    }

    fn bytes(&self) -> [u8; 32] {
        let mut output = [0; 32];
        for (chunk, &limb) in output.as_chunks_mut::<8>().0.iter_mut().zip(&self.0) {
            *chunk = limb.to_le_bytes();
        }
        output
    }
}

impl Drop for Scalar {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

pub struct SigningKey {
    scalar: Scalar,
    prefix: Secret<32>,
    pub public: [u8; 32],
}

impl SigningKey {
    pub fn new(seed: &[u8; 32]) -> Self {
        let mut expanded = Secret(sha512::hash(&[seed]));
        expanded.0[0] &= 248;
        expanded.0[31] = (expanded.0[31] & 63) | 64;
        let scalar = Scalar::reduced(&expanded.0[..32]);
        let public = Point::BASE.multiply(&scalar).pack();
        Self {
            scalar,
            prefix: Secret(expanded.0[32..].try_into().unwrap()),
            public,
        }
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let nonce = Secret(sha512::hash(&[&self.prefix.0, message]));
        let r = Scalar::reduced(&nonce.0);
        let point = Point::BASE.multiply(&r).pack();
        let challenge = Scalar::reduced(&sha512::hash(&[&point, &self.public, message]));
        let s = challenge.mul_add(&self.scalar, &r);
        let mut signature = [0; 64];
        signature[..32].copy_from_slice(&point);
        signature[32..].copy_from_slice(&s.bytes());
        signature
    }
}

pub fn verify(public: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let Some(key) = Point::unpack(*public) else {
        return false;
    };
    let Some(r) = Point::unpack(signature[..32].try_into().unwrap()) else {
        return false;
    };
    let s = Scalar::reduced(&signature[32..]);
    if !equal(&s.bytes(), &signature[32..])
        || key.identity()
        || !key.multiply(&Scalar::L).identity()
        || !r.multiply(&Scalar::L).identity()
    {
        return false;
    }
    let h = Scalar::reduced(&sha512::hash(&[&signature[..32], public, message]));
    equal(
        &Point::BASE.multiply(&s).pack(),
        &r.add(key.multiply(&h)).pack(),
    )
}
