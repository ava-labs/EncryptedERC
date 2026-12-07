mod config;
mod encoding;
mod rap;
mod relation;
pub mod wallet;
mod wire;

use std::sync::LazyLock;

use p3_field::{PrimeCharacteristicRing, PrimeField64};
use sha3::{Digest, Keccak512};

use config::Challenge;
pub use config::Val;
use relation::TransferAir;

pub const N: usize = 4096;
const AMOUNT_BITS: usize = 63;
pub const MAX_AMOUNT: u64 = (1u64 << AMOUNT_BITS) - 1;
pub type Error = &'static str;
pub struct Witness(relation::TraceWitness, [u8; 64]);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    pub chain_id: [u8; 32],
    pub contract: [u8; 20],
    pub token_id: [u8; 32],
    pub sender: [u8; 20],
    pub receiver: [u8; 20],
    pub auditor: [u8; 20],
    pub auditor_epoch: u64,
    pub spend_nonce: u64,
    pub checkpoint_index: u64,
}

impl Context {
    const BYTES: usize = 2 * 32 + 4 * 20 + 3 * 8;

    fn write(&self, out: &mut Vec<u8>) {
        out.extend(self.chain_id);
        out.extend(self.contract);
        out.extend(self.token_id);
        out.extend(self.sender);
        out.extend(self.receiver);
        out.extend(self.auditor);
        out.extend(self.auditor_epoch.to_be_bytes());
        out.extend(self.spend_nonce.to_be_bytes());
        out.extend(self.checkpoint_index.to_be_bytes());
    }

    fn read(bytes: &mut &[u8]) -> Result<Self, Error> {
        fn take<const K: usize>(bytes: &mut &[u8]) -> Result<[u8; K], Error> {
            let (field, rest) = bytes.split_first_chunk().ok_or("short transfer context")?;
            *bytes = rest;
            Ok(*field)
        }
        Ok(Self {
            chain_id: take(bytes)?,
            contract: take(bytes)?,
            token_id: take(bytes)?,
            sender: take(bytes)?,
            receiver: take(bytes)?,
            auditor: take(bytes)?,
            auditor_epoch: u64::from_be_bytes(take(bytes)?),
            spend_nonce: u64::from_be_bytes(take(bytes)?),
            checkpoint_index: u64::from_be_bytes(take(bytes)?),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ciphertext {
    pub c0: Vec<Val>,
    pub c1: Vec<Val>,
}

impl Ciphertext {
    pub fn validate(&self) -> Result<(), Error> {
        if self.c0.len() != N || self.c1.len() != N {
            return Err("wrong GBFV polynomial length");
        }
        Ok(())
    }

    pub const PACKED_BYTES: usize = 2 * N * 8;

    fn write_words(&self, mut write: impl FnMut([u8; 8])) -> Result<(), Error> {
        self.validate()?;
        for x in self.c0.iter().chain(&self.c1) {
            write(x.as_canonical_u64().to_le_bytes());
        }
        Ok(())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::with_capacity(Self::PACKED_BYTES);
        self.write_words(|w| bytes.extend(w))?;
        Ok(bytes)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() != Self::PACKED_BYTES {
            return Err("wrong GBFV byte length");
        }
        let poly = |bytes: &[u8]| {
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|&word| {
                    let x = u64::from_le_bytes(word);
                    (x < Val::ORDER_U64)
                        .then(|| Val::new(x))
                        .ok_or("noncanonical GBFV coefficient")
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let (a, b) = bytes.split_at(N * 8);
        Ok(Self {
            c0: poly(a)?,
            c1: poly(b)?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keys {
    pub sender: Ciphertext,
    pub receiver: Ciphertext,
    pub auditor: Ciphertext,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub context: Context,
    pub keys: Keys,
    pub balance: Ciphertext,
    pub change: Ciphertext,
    pub credit: Ciphertext,
    pub audit: Ciphertext,
}

static AMOUNT_ENCODING: LazyLock<Vec<Val>> = LazyLock::new(|| encoding::slot_encoding(0));

impl Statement {
    pub const PACKED_BYTES: usize = Context::BYTES + 7 * Ciphertext::PACKED_BYTES;

    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::with_capacity(Self::PACKED_BYTES);
        self.context.write(&mut bytes);
        for pair in self.public_polys() {
            pair.write_words(|w| bytes.extend(w))?;
        }
        Ok(bytes)
    }

    pub fn from_bytes(mut bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() != Self::PACKED_BYTES {
            return Err("wrong transfer statement length");
        }
        let context = Context::read(&mut bytes)?;
        let mut items = bytes.chunks_exact(Ciphertext::PACKED_BYTES);
        let mut pair = || Ciphertext::from_bytes(items.next().ok_or("missing GBFV pair")?);
        Ok(Self {
            context,
            keys: Keys {
                sender: pair()?,
                receiver: pair()?,
                auditor: pair()?,
            },
            balance: pair()?,
            change: pair()?,
            credit: pair()?,
            audit: pair()?,
        })
    }

    fn public_polys(&self) -> [&Ciphertext; 7] {
        [
            &self.keys.sender,
            &self.keys.receiver,
            &self.keys.auditor,
            &self.balance,
            &self.change,
            &self.credit,
            &self.audit,
        ]
    }

    fn digest(&self) -> Result<[u8; 64], Error> {
        let mut h = Keccak512::new();
        h.update(b"pq-eerc:transfer-statement:PN12B2:u63");
        let mut context = Vec::with_capacity(Context::BYTES);
        self.context.write(&mut context);
        h.update(context);
        for pair in self.public_polys() {
            pair.write_words(|word| h.update(word))?;
        }
        Ok(h.finalize().into())
    }

    fn evaluations(&self, gamma: Challenge) -> Vec<Challenge> {
        let powers: Vec<_> = gamma.powers().take(N).collect();
        let eval = |poly: &[Val]| -> Challenge {
            poly.iter().zip(&powers).map(|(&c, &power)| power * c).sum()
        };
        let mut values = Vec::with_capacity(16);
        values.push(eval(&AMOUNT_ENCODING));
        for pair in self.public_polys() {
            values.extend([eval(&pair.c0), eval(&pair.c1)]);
        }
        values.push(gamma.exp_u64(N as u64) - gamma.exp_u64(N as u64 / 2) + Challenge::ONE);
        values
    }
}

fn transcript_input(digest: &[u8; 64]) -> [Val; 32] {
    let words = digest.as_chunks::<2>().0;
    std::array::from_fn(|i| Val::from_u16(u16::from_le_bytes(words[i])))
}

pub fn prove(statement: &Statement, witness: &Witness) -> Result<Vec<u8>, Error> {
    let digest = statement.digest()?;
    if digest != witness.1 {
        return Err("witness was prepared for a different statement");
    }
    let public = transcript_input(&digest);
    let config = config::prover_config()?;
    let proof = rap::prove(
        &config,
        &TransferAir,
        witness.0.main_trace(),
        &public,
        |gamma| witness.0.round2(gamma, statement.evaluations(gamma)),
    )
    .map_err(|p3_uni_stark::ProvingError::Pcs { phase, .. }| phase)?;
    wire::encode(&proof)
}

pub fn verify(statement: &Statement, encoded_proof: &[u8]) -> Result<(), Error> {
    let proof = wire::decode(encoded_proof)?;
    let public = transcript_input(&statement.digest()?);
    let config = config::verifier_config();
    rap::verify(&config, &TransferAir, &proof, &public, |gamma| {
        statement.evaluations(gamma)
    })
    .map_err(|_| "invalid transfer proof")
}
