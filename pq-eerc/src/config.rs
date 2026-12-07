use p3_challenger::{HashChallenger, SerializingChallenger64};
use p3_commit::ExtensionMmcs;
use p3_dft::Radix2DitParallel;
use p3_field::extension::BinomialExtensionField;
use p3_fri::{FriParameters, HidingFriPcs};
use p3_goldilocks::Goldilocks;
use p3_merkle_tree::MerkleTreeHidingMmcs;
use p3_symmetric::{CompressionFunctionFromHasher, CryptographicHasher, SerializingHasher};
use p3_uni_stark::StarkConfig;
use rand::SeedableRng;
use rand::rngs::{StdRng, SysRng};
use sha3::{Digest, Keccak384, Keccak512};

pub type Val = Goldilocks;
pub type Challenge = BinomialExtensionField<Val, EXTENSION_DEGREE>;
pub type Config = StarkConfig<Pcs, Challenge, Challenger>;

pub(crate) const EXTENSION_DEGREE: usize = 5;
pub(crate) const DIGEST_WORDS: usize = 6;
pub(crate) const SALT_ELEMS: usize = 4;
pub(crate) const CAP_HEIGHT: usize = 2;
pub(crate) const LOG_BLOWUP: usize = 6;
pub(crate) const LOG_FINAL_LEN: usize = 7;
pub(crate) const MAX_LOG_ARITY: usize = 3;
pub(crate) const NUM_QUERIES: usize = 48;
pub(crate) const NUM_RANDOM_CODEWORDS: usize = EXTENSION_DEGREE;

const LEAF: u8 = 0;
const NODE: u8 = 1;
const TRANSCRIPT: u8 = 2;
const PROTOCOL: &[u8] = b"pq-eerc:transfer:PN12B2:u63:keccak384-tree:keccak512-transcript";
const GRINDING_BITS: usize = 8;
const _: () = assert!(crate::N == 4096 && crate::N >= 2 * (NUM_QUERIES + 2 * EXTENSION_DEGREE));

#[derive(Clone, Copy, Debug)]
pub struct TaggedKeccak<const TAG: u8>;

impl<const TAG: u8> CryptographicHasher<u64, [u64; DIGEST_WORDS]> for TaggedKeccak<TAG> {
    fn hash_iter<I: IntoIterator<Item = u64>>(&self, input: I) -> [u64; DIGEST_WORDS] {
        let mut hash = Keccak384::new_with_prefix([TAG]);
        for word in input {
            hash.update(word.to_le_bytes());
        }
        let bytes = hash.finalize();
        let (words, _) = bytes.as_chunks::<8>();
        core::array::from_fn(|i| u64::from_le_bytes(words[i]))
    }
}

impl CryptographicHasher<u8, [u8; 64]> for TaggedKeccak<TRANSCRIPT> {
    fn hash_iter<I: IntoIterator<Item = u8>>(&self, input: I) -> [u8; 64] {
        let mut hash = Keccak512::new_with_prefix([TRANSCRIPT]);
        hash.update(input.into_iter().collect::<Vec<_>>());
        hash.finalize().into()
    }
}

type LeafHash = SerializingHasher<TaggedKeccak<LEAF>>;
type Compress = CompressionFunctionFromHasher<TaggedKeccak<NODE>, 2, DIGEST_WORDS>;
type ValMmcs =
    MerkleTreeHidingMmcs<Val, u64, LeafHash, Compress, StdRng, 2, DIGEST_WORDS, SALT_ELEMS>;
type ChallengeMmcs = ExtensionMmcs<Val, Challenge, ValMmcs>;
type Challenger = SerializingChallenger64<Val, HashChallenger<u8, TaggedKeccak<TRANSCRIPT>, 64>>;
type Pcs = HidingFriPcs<Val, Radix2DitParallel<Val>, ValMmcs, ChallengeMmcs, StdRng>;

fn hiding_mmcs(rng: StdRng) -> ValMmcs {
    ValMmcs::new(
        LeafHash::new(TaggedKeccak),
        Compress::new(TaggedKeccak),
        CAP_HEIGHT,
        rng,
    )
}

fn fixed_config(mut rng: StdRng) -> Config {
    let fri = FriParameters {
        log_blowup: LOG_BLOWUP,
        log_final_poly_len: LOG_FINAL_LEN,
        max_log_arity: MAX_LOG_ARITY,
        num_queries: NUM_QUERIES,
        batch_proof_of_work_bits: GRINDING_BITS,
        commit_proof_of_work_bits: GRINDING_BITS,
        query_proof_of_work_bits: GRINDING_BITS,
        mmcs: ChallengeMmcs::new(hiding_mmcs(StdRng::from_rng(&mut rng))),
    };
    let pcs = Pcs::new(
        Radix2DitParallel::default(),
        hiding_mmcs(StdRng::from_rng(&mut rng)),
        fri,
        NUM_RANDOM_CODEWORDS,
        rng,
    );
    let profile = [
        LOG_BLOWUP,
        LOG_FINAL_LEN,
        MAX_LOG_ARITY,
        NUM_QUERIES,
        CAP_HEIGHT,
        SALT_ELEMS,
        NUM_RANDOM_CODEWORDS,
        EXTENSION_DEGREE,
        DIGEST_WORDS,
        GRINDING_BITS,
    ];
    let mut domain = PROTOCOL.to_vec();
    domain.extend(profile.map(|v| u8::try_from(v).expect("fixed profile parameter")));
    let challenger = Challenger::new(HashChallenger::new(domain, TaggedKeccak));
    Config::new(pcs, challenger)
}

pub(crate) fn prover_config() -> Result<Config, crate::Error> {
    let rng = StdRng::try_from_rng(&mut SysRng)
        .map_err(|_| "OS entropy unavailable for proof blinding")?;
    Ok(fixed_config(rng))
}

pub(crate) fn verifier_config() -> Config {
    // Verification never samples masks or commits a trace.
    fixed_config(StdRng::from_seed([0; 32]))
}

#[cfg(test)]
mod tests {
    use p3_commit::Mmcs;
    use p3_field::{PrimeCharacteristicRing, PrimeField64};
    use p3_matrix::dense::RowMajorMatrix;
    use p3_symmetric::PseudoCompressionFunction;

    use super::*;

    #[test]
    fn canonical_merkle_bytes() {
        let hash = LeafHash::new(TaggedKeccak);
        let a = Val::new(Val::ORDER_U64);
        let b = Val::from_u64(0x0807_0605_0403_0201);
        let leaf: [u64; DIGEST_WORDS] = hash.hash_iter([a, b]);
        assert_eq!(leaf, hash.hash_iter([Val::ZERO, b]));
        let bytes = leaf.map(u64::to_le_bytes).concat();
        let expected = Keccak384::digest([LEAF, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(bytes.as_slice(), &expected[..]);

        let parent = Compress::new(TaggedKeccak).compress([leaf; 2]);
        let mut expected = Keccak384::new_with_prefix([NODE]);
        expected.update(&bytes);
        expected.update(&bytes);
        assert_eq!(
            parent.map(u64::to_le_bytes).concat(),
            &expected.finalize()[..]
        );
    }

    #[test]
    fn cloned_commitments_use_fresh_salts() {
        let mmcs = hiding_mmcs(StdRng::from_seed([7; 32]));
        let row = || RowMajorMatrix::new_col(vec![Val::ZERO; 4]);
        mmcs.commit_matrix(row());
        let cloned = mmcs.clone();
        assert_ne!(mmcs.commit_matrix(row()).0, cloned.commit_matrix(row()).0);
    }
}
