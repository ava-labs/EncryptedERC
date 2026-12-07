use std::sync::LazyLock;

use p3_dft::{Radix2DitParallel, TwoAdicSubgroupDft};
use p3_field::{PrimeCharacteristicRing, PrimeField64};
use rand::rngs::{StdRng, SysRng};
use rand::{CryptoRng, Rng, SeedableRng};

use crate::config::Val;
use crate::encoding::SLOTS;
use crate::relation::TraceWitness;
use crate::{AMOUNT_ENCODING, Ciphertext, Context, Error, Keys, MAX_AMOUNT, N, Statement, Witness};

const _: () = assert!(N == 4096);
const FRESH_BOUND: i64 = 19;
const NOISE_MIN: i64 = -(1 << 30);
const NOISE_MAX: i64 = (1 << 30) - 1;
type Poly = Vec<Val>;

static DFT: LazyLock<Radix2DitParallel<Val>> = LazyLock::new(Radix2DitParallel::default);

// Below degree 64 beta is constant, so D[1] = D[0] / root.
static SLOT_ZERO_ROOT: LazyLock<Val> = LazyLock::new(|| AMOUNT_ENCODING[0] / AMOUNT_ENCODING[1]);

pub struct KeyPair {
    secret: Poly,
    public: Ciphertext,
}

impl KeyPair {
    pub fn generate() -> Self {
        let rng = &mut fresh_rng().expect("OS entropy unavailable for GBFV key generation");
        let secret = ternary(rng);
        let c1 = (0..N)
            .map(|_| {
                loop {
                    let x = rng.next_u64();
                    if x < Val::ORDER_U64 {
                        break Val::from_u64(x);
                    }
                }
            })
            .collect::<Poly>();
        let (mut c0, _) = ring_product(&c1, &secret);
        for (c, e) in c0.iter_mut().zip(gaussian(rng)) {
            *c = -(*c + e);
        }
        Self {
            secret,
            public: Ciphertext { c0, c1 },
        }
    }

    pub fn public_key(&self) -> &Ciphertext {
        &self.public
    }

    pub fn from_parts(secret: &[i8], public: Ciphertext) -> Result<Self, Error> {
        if secret.len() != N || !secret.iter().all(|v| (-1..=1).contains(v)) {
            return Err("invalid PN12B2 ternary secret");
        }
        let pair = Self {
            secret: secret.iter().map(|&v| Val::from_i8(v)).collect(),
            public,
        };
        pair.key_opening()?;
        Ok(pair)
    }

    pub fn decrypt(&self, ciphertext: &Ciphertext) -> Result<u64, Error> {
        Ok(self.open(ciphertext)?.balance)
    }

    fn phase(&self, ciphertext: &Ciphertext) -> Result<(Poly, Poly), Error> {
        ciphertext.validate()?;
        let (mut phase, quotient) = ring_product(&ciphertext.c1, &self.secret);
        for (p, c) in phase.iter_mut().zip(&ciphertext.c0) {
            *p += *c;
        }
        Ok((phase, quotient))
    }

    fn key_opening(&self) -> Result<(Poly, Poly), Error> {
        let (mut noise, quotient) = self.phase(self.public_key())?;
        for e in &mut noise {
            *e = -*e;
            if !(-FRESH_BOUND..=FRESH_BOUND).contains(&centered(*e)) {
                return Err("public key noise outside PN12B2 range");
            }
        }
        Ok((noise, quotient))
    }

    fn open(&self, ciphertext: &Ciphertext) -> Result<Opening, Error> {
        let (mut noise, quotient) = self.phase(ciphertext)?;
        let value = decode_slot_zero(&noise);
        let balance = value.as_canonical_u64();
        check_amount(balance)?;
        for (c, m) in noise.iter_mut().zip(encode(value)) {
            *c -= m;
        }
        if !noise
            .iter()
            .all(|&x| (NOISE_MIN..=NOISE_MAX).contains(&centered(x)))
        {
            return Err("balance decryption noise outside protocol range");
        }
        Ok(Opening {
            balance,
            noise,
            quotient,
        })
    }
}

struct Opening {
    balance: u64,
    noise: Poly,
    quotient: Poly,
}

fn fresh_rng() -> Result<StdRng, Error> {
    StdRng::try_from_rng(&mut SysRng).map_err(|_| "OS entropy unavailable")
}

fn ternary(rng: &mut impl CryptoRng) -> Poly {
    (0..N)
        .map(|_| {
            loop {
                match rng.next_u32() & 3 {
                    0 => break Val::ZERO,
                    1 => break Val::ONE,
                    2 => break Val::NEG_ONE,
                    _ => continue,
                }
            }
        })
        .collect()
}

fn gaussian(rng: &mut impl CryptoRng) -> Poly {
    let mut uniform = || (rng.next_u64() >> 11) as f64 / (1u64 << 53) as f64;
    let mut out = Vec::with_capacity(N);
    while out.len() < N {
        let u = uniform();
        if u == 0.0 {
            continue;
        }
        let radius = (-2.0 * u.ln()).sqrt();
        let (sin, cos) = (std::f64::consts::TAU * uniform()).sin_cos();
        for z in [cos, sin] {
            let e = (3.2 * (radius * z)).round() as i64;
            if (-FRESH_BOUND..=FRESH_BOUND).contains(&e) {
                out.push(Val::from_i64(e));
                if out.len() == N {
                    break;
                }
            }
        }
    }
    out
}

fn ring_product(a: &[Val], b: &[Val]) -> (Poly, Poly) {
    let transform = |p: &[Val]| {
        let mut v = p.to_vec();
        v.resize(2 * N, Val::ZERO);
        DFT.dft(v)
    };
    let mut spectrum = transform(a);
    for (x, y) in spectrum.iter_mut().zip(transform(b)) {
        *x *= y;
    }
    let mut product = DFT.idft(spectrum);
    // Descending division by x^N - x^(N/2) + 1 leaves the quotient in the upper half.
    for i in (0..N).rev() {
        let q = product[i + N];
        product[i + N / 2] += q;
        product[i] -= q;
    }
    let quotient = product.split_off(N);
    (product, quotient)
}

fn check_amount(value: u64) -> Result<(), Error> {
    if value > MAX_AMOUNT {
        return Err("value exceeds unsigned 63-bit range");
    }
    Ok(())
}

fn encode(value: Val) -> impl Iterator<Item = Val> {
    AMOUNT_ENCODING.iter().map(move |&d| value * d)
}

fn centered(x: Val) -> i64 {
    let x = x.as_canonical_u64();
    if x > Val::ORDER_U64 / 2 {
        -((Val::ORDER_U64 - x) as i64)
    } else {
        x as i64
    }
}

fn decode_slot_zero(phase: &[Val]) -> Val {
    let mut product = vec![0i128; N + SLOTS];
    for (i, &ci) in phase.iter().enumerate() {
        let c = i128::from(centered(ci));
        product[i + SLOTS] += c;
        product[i] -= 2 * c;
    }
    for i in 0..SLOTS {
        let c = product[N + i];
        product[i + N / 2] += c;
        product[i] -= c;
    }
    let q = i128::from(Val::ORDER_U64);
    let mut m = [Val::ZERO; SLOTS];
    for (i, &x) in product[..N].iter().enumerate().rev() {
        let rounded = (x + q / 2).div_euclid(q);
        let j = i % SLOTS;
        m[j] = m[j].double() + Val::from_i64(rounded as i64);
    }
    m.iter()
        .rev()
        .fold(Val::ZERO, |v, &c| v * *SLOT_ZERO_ROOT + c)
}

struct Encryption {
    ciphertext: Ciphertext,
    randomness: [Poly; 3],
    quotients: [Poly; 2],
}

fn encrypt(key: &Ciphertext, value: u64, rng: &mut impl CryptoRng) -> Result<Encryption, Error> {
    check_amount(value)?;
    key.validate()?;
    let u = ternary(rng);
    let e0 = gaussian(rng);
    let e1 = gaussian(rng);
    let (mut c0, q0) = ring_product(&key.c0, &u);
    let (mut c1, q1) = ring_product(&key.c1, &u);
    for ((c, &e), m) in c0.iter_mut().zip(&e0).zip(encode(Val::from_u64(value))) {
        *c += e + m;
    }
    for (c, &e) in c1.iter_mut().zip(&e1) {
        *c += e;
    }
    Ok(Encryption {
        ciphertext: Ciphertext { c0, c1 },
        randomness: [u, e0, e1],
        quotients: [q0, q1],
    })
}

pub fn fund(key: &Ciphertext, value: u64) -> Result<Ciphertext, Error> {
    Ok(encrypt(key, value, &mut fresh_rng()?)?.ciphertext)
}

fn combine(a: &Ciphertext, b: &Ciphertext, op: fn(Val, Val) -> Val) -> Result<Ciphertext, Error> {
    a.validate()?;
    b.validate()?;
    let apply = |x: &[Val], y: &[Val]| x.iter().zip(y).map(|(&x, &y)| op(x, y)).collect();
    Ok(Ciphertext {
        c0: apply(&a.c0, &b.c0),
        c1: apply(&a.c1, &b.c1),
    })
}

pub fn add(a: &Ciphertext, b: &Ciphertext) -> Result<Ciphertext, Error> {
    combine(a, b, |x, y| x + y)
}

pub fn sub(a: &Ciphertext, b: &Ciphertext) -> Result<Ciphertext, Error> {
    combine(a, b, |x, y| x - y)
}

pub fn prepare_transfer(
    context: Context,
    balance: &Ciphertext,
    sender: &KeyPair,
    receiver: &Ciphertext,
    auditor: &Ciphertext,
    amount: u64,
) -> Result<(Statement, Witness), Error> {
    check_amount(amount)?;
    let opening = sender.open(balance)?;
    let remaining = opening
        .balance
        .checked_sub(amount)
        .ok_or("insufficient funds")?;
    let (key_noise, q_key) = sender.key_opening()?;

    let mut polys = vec![sender.secret.clone(), key_noise, opening.noise];
    let mut quotients = vec![q_key, opening.quotient];
    let mut rng = fresh_rng()?;
    let mut leg = |key: &Ciphertext, value: u64| -> Result<Ciphertext, Error> {
        let enc = encrypt(key, value, &mut rng)?;
        polys.extend(enc.randomness);
        quotients.extend(enc.quotients);
        Ok(enc.ciphertext)
    };
    let change = leg(sender.public_key(), remaining)?;
    let credit = leg(receiver, amount)?;
    let audit = leg(auditor, amount)?;
    polys.extend(quotients);
    let statement = Statement {
        context,
        keys: Keys {
            sender: sender.public_key().clone(),
            receiver: receiver.clone(),
            auditor: auditor.clone(),
        },
        balance: balance.clone(),
        change,
        credit,
        audit,
    };
    let digest = statement.digest()?;
    Ok((
        statement,
        Witness(
            TraceWitness {
                polys,
                balance: opening.balance,
                amount,
            },
            digest,
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::slot_encoding;

    const B: u64 = 1 << 32;

    #[test]
    fn import_key() {
        let key = KeyPair::generate();
        let secret: Vec<_> = key.secret.iter().map(|&x| centered(x) as i8).collect();
        let public = key.public_key().clone();
        let imported = KeyPair::from_parts(&secret, public.clone()).unwrap();
        assert_eq!(
            imported.decrypt(&fund(&public, MAX_AMOUNT).unwrap()),
            Ok(MAX_AMOUNT)
        );
        assert!(KeyPair::from_parts(&secret, KeyPair::generate().public).is_err());
        assert!(KeyPair::from_parts(&secret[1..], public.clone()).is_err());
        assert!(KeyPair::from_parts(&vec![2; N], public).is_err());
    }

    #[test]
    fn slot_zero_decoder_vector() {
        let phase: Poly = (1..=N as u64)
            .map(|i| Val::from_u64(i.wrapping_mul(0x9e37_79b9_7f4a_7c15)))
            .collect();
        assert_eq!(
            decode_slot_zero(&phase).as_canonical_u64(),
            16_754_516_214_852_897_801
        );
    }

    #[test]
    fn single_slot_range() {
        let key = KeyPair::generate();
        let public = key.public_key();
        for value in [0, B - 1, B, B + 1, MAX_AMOUNT] {
            let ct = fund(public, value).unwrap();
            assert_eq!(key.decrypt(&ct), Ok(value));
        }
        let old = fund(public, MAX_AMOUNT).unwrap();
        for value in [MAX_AMOUNT + 1, Val::ORDER_U64 - 1, Val::ORDER_U64, u64::MAX] {
            assert!(fund(public, value).is_err());
            assert!(
                prepare_transfer(Context::default(), &old, &key, public, public, value).is_err()
            );
        }
    }

    #[test]
    fn signed_noise() {
        let mut key = KeyPair::generate();
        let mut ct = fund(key.public_key(), MAX_AMOUNT).unwrap();
        let noise = key.open(&ct).unwrap().noise;
        for (i, bound) in [(0, NOISE_MIN), (N / 2, NOISE_MAX), (N - 1, NOISE_MIN)] {
            ct.c0[i] += Val::from_i64(bound) - noise[i];
        }
        assert_eq!(key.decrypt(&ct), Ok(MAX_AMOUNT));
        for (i, step) in [(0, Val::NEG_ONE), (N / 2, Val::ONE)] {
            ct.c0[i] += step;
            assert_eq!(
                key.decrypt(&ct),
                Err("balance decryption noise outside protocol range")
            );
            ct.c0[i] -= step;
        }
        let one = fund(key.public_key(), 1).unwrap();
        assert_eq!(
            key.decrypt(&add(&ct, &one).unwrap()),
            Err("value exceeds unsigned 63-bit range")
        );
        let mut extra_slot = one.clone();
        for (p, d) in extra_slot.c0.iter_mut().zip(slot_encoding(1)) {
            *p += d;
        }
        assert_eq!(
            key.decrypt(&extra_slot),
            Err("balance decryption noise outside protocol range")
        );
        let public = key.public_key().clone();
        key.public.c0[0] += Val::from_u32(2 * FRESH_BOUND as u32 + 1);
        assert!(matches!(
            prepare_transfer(Context::default(), &one, &key, &public, &public, 1),
            Err("public key noise outside PN12B2 range")
        ));
        let malformed = Ciphertext {
            c0: Vec::new(),
            c1: vec![Val::ZERO; N],
        };
        assert!(key.decrypt(&malformed).is_err());
        assert!(fund(&malformed, 1).is_err());
        assert!(add(&malformed, &ct).is_err());
        assert!(sub(&ct, &malformed).is_err());
    }

    #[test]
    fn transfer_and_quotients() {
        let sender = KeyPair::generate();
        let receiver = KeyPair::generate();
        let auditor = KeyPair::generate();
        let checkpoint = add(
            &fund(sender.public_key(), B - 1).unwrap(),
            &fund(sender.public_key(), 2).unwrap(),
        )
        .unwrap();
        assert_eq!(sender.decrypt(&checkpoint), Ok(B + 1));
        let prepare = |amount| {
            prepare_transfer(
                Context::default(),
                &checkpoint,
                &sender,
                receiver.public_key(),
                auditor.public_key(),
                amount,
            )
        };
        assert!(matches!(prepare(B + 2), Err("insufficient funds")));
        let (st, Witness(w, _)) = prepare(B).unwrap();
        assert_eq!((w.balance, w.amount), (B + 1, B));
        assert_eq!(sender.decrypt(&st.change), Ok(1));
        assert_eq!(receiver.decrypt(&st.credit), Ok(B));
        assert_eq!(auditor.decrypt(&st.audit), Ok(B));
        let concurrent = add(&checkpoint, &fund(sender.public_key(), 55).unwrap()).unwrap();
        let current = add(&sub(&concurrent, &st.balance).unwrap(), &st.change).unwrap();
        assert_eq!(sender.decrypt(&current), Ok(56));
        assert_eq!(w.polys.len(), 20);
        assert!(w.polys.iter().all(|p| p.len() == N));
        for i in [0, 3, 6, 9] {
            assert!(w.polys[i].iter().all(|&x| (-1..=1).contains(&centered(x))));
        }
        for i in [1, 4, 5, 7, 8, 10, 11] {
            assert!(
                w.polys[i]
                    .iter()
                    .all(|&x| (-FRESH_BOUND..=FRESH_BOUND).contains(&centered(x)))
            );
        }
        let gamma = Val::from_u32(37);
        let eval = |p: &[Val]| p.iter().rev().fold(Val::ZERO, |v, &c| v * gamma + c);
        let phi = gamma.exp_u64(N as u64) - gamma.exp_u64((N / 2) as u64) + Val::ONE;
        let p: Vec<_> = w.polys.iter().map(|poly| eval(poly)).collect();
        let key = sender.public_key();
        assert_eq!(eval(&key.c0) + eval(&key.c1) * p[0] + p[1], phi * p[12]);
        assert_eq!(
            eval(&st.balance.c0) + eval(&st.balance.c1) * p[0]
                - eval(&AMOUNT_ENCODING) * Val::from_u64(B + 1)
                - p[2],
            phi * p[13]
        );
        for (i, (key, ct, value)) in [
            (key, &st.change, 1),
            (receiver.public_key(), &st.credit, B),
            (auditor.public_key(), &st.audit, B),
        ]
        .into_iter()
        .enumerate()
        {
            let j = 3 + 3 * i;
            let k = 14 + 2 * i;
            assert_eq!(
                eval(&key.c0) * p[j] + eval(&AMOUNT_ENCODING) * Val::from_u64(value) + p[j + 1]
                    - eval(&ct.c0),
                phi * p[k]
            );
            assert_eq!(
                eval(&key.c1) * p[j] + p[j + 2] - eval(&ct.c1),
                phi * p[k + 1]
            );
        }
    }
}
