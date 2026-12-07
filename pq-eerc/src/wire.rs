use p3_field::{BasedVectorSpace, PrimeField64};
use p3_fri::{BatchMultiOpening, CommitPhaseMultiStep, FriProof, fold_schedule};
use p3_merkle_tree::{MerkleCap, PrunedMerklePaths};

use crate::config::{
    CAP_HEIGHT, Challenge, Config, DIGEST_WORDS, EXTENSION_DEGREE as D, LOG_BLOWUP, LOG_FINAL_LEN,
    MAX_LOG_ARITY, NUM_QUERIES, NUM_RANDOM_CODEWORDS as MASKS, SALT_ELEMS, Val,
};
use crate::rap::{RapAir, RapCommitments, RapOpenedValues, RapProof};
use crate::{Error, N, TransferAir};

const MAGIC: &[u8; 4] = b"EERC";
const DEGREE_BITS: usize = N.ilog2() as usize + 1;
const HEIGHT: usize = DEGREE_BITS + LOG_BLOWUP;
const _: () = assert!(NUM_QUERIES > 0 && NUM_QUERIES * HEIGHT <= u16::MAX as usize);

type Hash = [u64; DIGEST_WORDS];
type Cap = MerkleCap<Val, Hash>;
type MultiProof = (Vec<Vec<Vec<Val>>>, PrunedMerklePaths<u64, DIGEST_WORDS>);

#[derive(Clone, Copy)]
struct Batch {
    matrices: usize,
    points: usize,
    width: usize,
}

fn batches() -> [Batch; 4] {
    [
        Batch {
            matrices: 1,
            points: 1,
            width: D,
        },
        Batch {
            matrices: 1,
            points: 2,
            width: TransferAir.width(),
        },
        Batch {
            matrices: 1,
            points: 2,
            width: TransferAir.aux_width() * D,
        },
        Batch {
            matrices: TransferAir.quotient_chunks(),
            points: 1,
            width: D,
        },
    ]
}

struct Fold {
    height: usize,
    siblings: usize,
}

fn folds() -> Vec<Fold> {
    fold_schedule(&[HEIGHT], LOG_BLOWUP + LOG_FINAL_LEN, MAX_LOG_ARITY)
        .into_iter()
        .scan(HEIGHT, |height, arity| {
            *height -= arity;
            Some(Fold {
                height: *height,
                siblings: (1 << arity) - 1,
            })
        })
        .collect()
}

fn roots(height: usize) -> usize {
    1 << height.min(CAP_HEIGHT)
}

fn frontier_count(count: usize, height: usize) -> Result<u16, Error> {
    let depth = height.saturating_sub(CAP_HEIGHT);
    // At every fork on a least populated path, the number of covered leaves at least doubles going up.
    let min = depth.saturating_sub(NUM_QUERIES.ilog2() as usize);
    let max = (CAP_HEIGHT..height).map(|h| NUM_QUERIES.min(1 << h)).sum();
    if !(min..=max).contains(&count) {
        return Err("invalid Merkle frontier length");
    }
    Ok(count as u16)
}

fn exact<T>(items: &[T], expected: usize) -> Result<&[T], Error> {
    (items.len() == expected)
        .then_some(items)
        .ok_or("wrong proof shape")
}

trait Element: Sized {
    const WORDS: usize;
    fn write(&self, bytes: &mut Vec<u8>);
    fn read(words: &[[u8; 8]]) -> Result<Self, Error>;
}

impl Element for Val {
    const WORDS: usize = 1;

    fn write(&self, bytes: &mut Vec<u8>) {
        bytes.extend(self.as_canonical_u64().to_le_bytes());
    }

    fn read(words: &[[u8; 8]]) -> Result<Self, Error> {
        let word = u64::from_le_bytes(words[0]);
        (word < Val::ORDER_U64)
            .then(|| Val::new(word))
            .ok_or("noncanonical field element")
    }
}

impl Element for Challenge {
    const WORDS: usize = D;

    fn write(&self, bytes: &mut Vec<u8>) {
        let coords: &[Val] = self.as_basis_coefficients_slice();
        for value in coords {
            value.write(bytes);
        }
    }

    fn read(words: &[[u8; 8]]) -> Result<Self, Error> {
        let mut coords = [Val::default(); D];
        for (coord, word) in coords.iter_mut().zip(words) {
            *coord = Val::read(std::slice::from_ref(word))?;
        }
        Ok(Self::new(coords))
    }
}

impl Element for Hash {
    const WORDS: usize = DIGEST_WORDS;

    fn write(&self, bytes: &mut Vec<u8>) {
        for word in self {
            bytes.extend(word.to_le_bytes());
        }
    }

    fn read(words: &[[u8; 8]]) -> Result<Self, Error> {
        Ok(std::array::from_fn(|i| u64::from_le_bytes(words[i])))
    }
}

struct Writer(Vec<u8>);

impl Writer {
    fn values<T: Element>(&mut self, values: &[T], count: usize) -> Result<(), Error> {
        for v in exact(values, count)? {
            v.write(&mut self.0);
        }
        Ok(())
    }

    fn rows<T: Element>(
        &mut self,
        rows: &[Vec<T>],
        count: usize,
        width: usize,
    ) -> Result<(), Error> {
        for row in exact(rows, count)? {
            self.values(row, width)?;
        }
        Ok(())
    }

    fn cube<T: Element>(
        &mut self,
        data: &[Vec<Vec<T>>],
        count: usize,
        rows: usize,
        width: usize,
    ) -> Result<(), Error> {
        for matrix in exact(data, count)? {
            self.rows(matrix, rows, width)?;
        }
        Ok(())
    }

    fn multiproof(
        &mut self,
        proof: &MultiProof,
        matrices: usize,
        hashes: usize,
    ) -> Result<(), Error> {
        self.cube(&proof.0, NUM_QUERIES, matrices, SALT_ELEMS)?;
        self.values(&proof.1.sibling_hashes, hashes)
    }
}

pub(crate) fn encode(proof: &RapProof<Config>) -> Result<Vec<u8>, Error> {
    if proof.degree_bits != DEGREE_BITS {
        return Err("wrong proof degree");
    }
    let batches = batches();
    let [_, main, aux, quotient] = batches;
    let folds = folds();
    let (masks, fri) = &proof.opening_proof;
    let inputs = exact(&fri.input_openings, batches.len())?;
    let steps = exact(&fri.commit_phase_openings, folds.len())?;
    let mut w = Writer(MAGIC.to_vec());

    // All four input trees open the same query indices at the same height.
    let input_hashes = inputs[0].opening_proof.1.sibling_hashes.len();
    w.0.extend(frontier_count(input_hashes, HEIGHT)?.to_le_bytes());
    for (fold, step) in folds.iter().zip(steps) {
        let count = step.opening_proof.1.sibling_hashes.len();
        w.0.extend(frontier_count(count, fold.height)?.to_le_bytes());
    }

    let c = &proof.commitments;
    for cap in [&c.main, &c.aux, &c.quotient_chunks, &c.random] {
        w.values(cap.roots(), roots(HEIGHT))?;
    }
    let o = &proof.opened_values;
    w.values(&o.main_local, main.width)?;
    w.values(&o.main_next, main.width)?;
    w.values(&o.aux_local_flat, aux.width)?;
    w.values(&o.aux_next_flat, aux.width)?;
    w.values(&o.random, D)?;
    w.rows(&o.quotient_chunks, quotient.matrices, D)?;
    for (batch, mask) in batches.iter().zip(exact(masks, batches.len())?) {
        w.cube(mask, batch.matrices, batch.points, MASKS)?;
    }

    fri.batch_pow_witness.write(&mut w.0);
    for (fold, cap) in folds
        .iter()
        .zip(exact(&fri.commit_phase_commits, folds.len())?)
    {
        w.values(cap.roots(), roots(fold.height))?;
    }
    w.values(&fri.commit_pow_witnesses, folds.len())?;
    w.values(&fri.final_poly, 1 << LOG_FINAL_LEN)?;
    fri.query_pow_witness.write(&mut w.0);
    for (batch, input) in batches.iter().zip(inputs) {
        w.cube(
            &input.opened_values,
            NUM_QUERIES,
            batch.matrices,
            batch.width + MASKS,
        )?;
        w.multiproof(&input.opening_proof, batch.matrices, input_hashes)?;
    }
    for (fold, step) in folds.iter().zip(steps) {
        w.rows(&step.sibling_values, NUM_QUERIES, fold.siblings)?;
        w.multiproof(
            &step.opening_proof,
            1,
            step.opening_proof.1.sibling_hashes.len(),
        )?;
    }
    Ok(w.0)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let (prefix, rest) = self.0.split_at_checked(n).ok_or("truncated proof")?;
        self.0 = rest;
        Ok(prefix)
    }

    fn count(&mut self, height: usize) -> Result<usize, Error> {
        let (count, rest) = self.0.split_first_chunk().ok_or("truncated proof")?;
        self.0 = rest;
        frontier_count(usize::from(u16::from_le_bytes(*count)), height).map(usize::from)
    }

    fn values<T: Element>(&mut self, count: usize) -> Result<Vec<T>, Error> {
        let words = self.take(count * T::WORDS * 8)?.as_chunks::<8>().0;
        words.chunks_exact(T::WORDS).map(T::read).collect()
    }

    fn word(&mut self) -> Result<Val, Error> {
        Val::read(self.take(8)?.as_chunks::<8>().0)
    }

    fn rows<T: Element>(&mut self, count: usize, width: usize) -> Result<Vec<Vec<T>>, Error> {
        (0..count).map(|_| self.values(width)).collect()
    }

    fn cube<T: Element>(
        &mut self,
        count: usize,
        rows: usize,
        width: usize,
    ) -> Result<Vec<Vec<Vec<T>>>, Error> {
        (0..count).map(|_| self.rows(rows, width)).collect()
    }

    fn multiproof(&mut self, matrices: usize, hashes: usize) -> Result<MultiProof, Error> {
        Ok((
            self.cube(NUM_QUERIES, matrices, SALT_ELEMS)?,
            PrunedMerklePaths {
                sibling_hashes: self.values(hashes)?,
            },
        ))
    }

    fn cap(&mut self, height: usize) -> Result<Cap, Error> {
        Ok(Cap::new(self.values(roots(height))?))
    }
}

pub(crate) fn decode(bytes: &[u8]) -> Result<RapProof<Config>, Error> {
    let mut r = Reader(bytes.strip_prefix(MAGIC).ok_or("wrong proof format")?);
    let batches = batches();
    let [_, main, aux, quotient] = batches;
    let folds = folds();
    let input_hashes = r.count(HEIGHT)?;
    let fold_hashes = folds
        .iter()
        .map(|fold| r.count(fold.height))
        .collect::<Result<Vec<_>, _>>()?;

    let commitments = RapCommitments {
        main: r.cap(HEIGHT)?,
        aux: r.cap(HEIGHT)?,
        quotient_chunks: r.cap(HEIGHT)?,
        random: r.cap(HEIGHT)?,
    };
    let opened_values = RapOpenedValues {
        main_local: r.values(main.width)?,
        main_next: r.values(main.width)?,
        aux_local_flat: r.values(aux.width)?,
        aux_next_flat: r.values(aux.width)?,
        random: r.values(D)?,
        quotient_chunks: r.rows(quotient.matrices, D)?,
    };
    let masks = batches
        .iter()
        .map(|b| r.cube(b.matrices, b.points, MASKS))
        .collect::<Result<_, _>>()?;

    let batch_pow_witness = r.word()?;
    let commit_phase_commits = folds
        .iter()
        .map(|fold| r.cap(fold.height))
        .collect::<Result<_, _>>()?;
    let commit_pow_witnesses = r.values(folds.len())?;
    let final_poly = r.values(1 << LOG_FINAL_LEN)?;
    let query_pow_witness = r.word()?;
    let input_openings = batches
        .iter()
        .map(|batch| {
            Ok(BatchMultiOpening {
                opened_values: r.cube(NUM_QUERIES, batch.matrices, batch.width + MASKS)?,
                opening_proof: r.multiproof(batch.matrices, input_hashes)?,
            })
        })
        .collect::<Result<_, Error>>()?;
    let commit_phase_openings = folds
        .iter()
        .zip(fold_hashes)
        .map(|(fold, hashes)| {
            Ok(CommitPhaseMultiStep {
                sibling_values: r.rows(NUM_QUERIES, fold.siblings)?,
                opening_proof: r.multiproof(1, hashes)?,
            })
        })
        .collect::<Result<_, Error>>()?;
    if !r.0.is_empty() {
        return Err("trailing proof data");
    }
    Ok(RapProof {
        degree_bits: DEGREE_BITS,
        commitments,
        opened_values,
        opening_proof: (
            masks,
            FriProof {
                batch_pow_witness,
                commit_phase_commits,
                commit_pow_witnesses,
                input_openings,
                commit_phase_openings,
                final_poly,
                query_pow_witness,
            },
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TaggedKeccak;
    use p3_commit::Mmcs;
    use p3_matrix::{Matrix, dense::RowMajorMatrix};
    use p3_merkle_tree::MerkleTreeHidingMmcs;
    use p3_symmetric::{CompressionFunctionFromHasher, SerializingHasher};
    use rand::{SeedableRng, rngs::StdRng};

    fn fixture() -> Vec<u8> {
        let chunks = TransferAir.quotient_chunks();
        let main = TransferAir.width();
        let aux = TransferAir.aux_width() * D;
        let folds = folds();
        let mut bytes = b"EERC".to_vec();
        let one_path = |height: usize| height.saturating_sub(CAP_HEIGHT);
        for height in std::iter::once(HEIGHT).chain(folds.iter().map(|f| f.height)) {
            bytes.extend((one_path(height) as u16).to_le_bytes());
        }
        let claims = 2 * (main + aux) + D * (1 + chunks);
        let masks = MASKS * (5 + chunks);
        let mut words = 4 * roots(HEIGHT) * DIGEST_WORDS + D * (claims + masks);
        words += 2 + folds.len() + (D << LOG_FINAL_LEN);
        words += NUM_QUERIES * (D + main + aux + chunks * D + (3 + chunks) * (MASKS + SALT_ELEMS));
        words += 4 * one_path(HEIGHT) * DIGEST_WORDS;
        for f in &folds {
            words += DIGEST_WORDS * (roots(f.height) + one_path(f.height));
            words += NUM_QUERIES * (f.siblings * D + SALT_ELEMS);
        }
        bytes.extend((1..=words as u64).flat_map(u64::to_le_bytes));
        bytes
    }

    #[test]
    fn canonical_roundtrip() {
        let mut bytes = fixture();
        let header = MAGIC.len() + 2 * (1 + folds().len());
        bytes[header..header + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        let mut proof = decode(&bytes).unwrap();
        assert_eq!(proof.commitments.main.roots()[0][0], u64::MAX);
        assert_eq!(encode(&proof).unwrap(), bytes);

        proof.opening_proof.1.batch_pow_witness = Val::new(Val::ORDER_U64);
        let canonical = encode(&proof).unwrap();
        assert_ne!(canonical, bytes);
        assert_eq!(
            decode(&canonical)
                .unwrap()
                .opening_proof
                .1
                .batch_pow_witness
                .as_canonical_u64(),
            0
        );
    }

    #[test]
    fn native_pruned_openings() {
        let height = 8;
        let leaves = 1 << height;
        let mmcs = MerkleTreeHidingMmcs::<Val, u64, _, _, _, 2, DIGEST_WORDS, SALT_ELEMS>::new(
            SerializingHasher::new(TaggedKeccak::<0>),
            CompressionFunctionFromHasher::new(TaggedKeccak::<1>),
            CAP_HEIGHT,
            StdRng::seed_from_u64(17),
        );
        let matrices = [0, leaves].map(|start| {
            RowMajorMatrix::new_col(
                (start..start + leaves)
                    .map(|i| Val::new(i as u64))
                    .collect(),
            )
        });
        let dimensions = matrices.each_ref().map(Matrix::dimensions);
        let (cap, tree) = mmcs.commit(matrices.into());
        for indices in [
            vec![1; NUM_QUERIES],
            (0..NUM_QUERIES).map(|i| i % 32).collect(),
            (0..NUM_QUERIES).map(|i| (53 * i) % leaves).collect(),
        ] {
            let (rows, proof) = mmcs.open_multi_batch(&indices, &tree);
            let n = proof.1.sibling_hashes.len();
            let mut w = Writer(frontier_count(n, height).unwrap().to_le_bytes().to_vec());
            w.cube(&rows, NUM_QUERIES, dimensions.len(), 1).unwrap();
            w.multiproof(&proof, dimensions.len(), n).unwrap();

            let mut r = Reader(&w.0);
            let n = r.count(height).unwrap();
            let rows = r.cube::<Val>(NUM_QUERIES, dimensions.len(), 1).unwrap();
            let proof = r.multiproof(dimensions.len(), n).unwrap();
            assert!(r.0.is_empty());
            mmcs.verify_multi_batch(&cap, &dimensions, &indices, &rows, &proof)
                .unwrap();
        }
    }

    #[test]
    fn reject_malformed_bytes() {
        let bytes = fixture();
        let header = MAGIC.len() + 2 * (1 + folds().len());
        for end in [
            0,
            MAGIC.len() - 1,
            MAGIC.len(),
            header - 1,
            header,
            bytes.len() / 2,
            bytes.len() - 1,
        ] {
            assert!(decode(&bytes[..end]).is_err());
        }
        let mut bad = bytes.clone();
        bad[0] ^= 1;
        assert_eq!(decode(&bad).err(), Some("wrong proof format"));
        for offset in (MAGIC.len()..header).step_by(2) {
            let mut bad = bytes.clone();
            bad[offset..offset + 2].copy_from_slice(&u16::MAX.to_le_bytes());
            assert_eq!(decode(&bad).err(), Some("invalid Merkle frontier length"));
        }
        let mut bad = bytes.clone();
        let coefficient = header + 4 * roots(HEIGHT) * DIGEST_WORDS * 8 + (D - 1) * 8;
        bad[coefficient..coefficient + 8].copy_from_slice(&Val::ORDER_U64.to_le_bytes());
        assert_eq!(decode(&bad).err(), Some("noncanonical field element"));
        let mut extra = bytes;
        extra.extend([0; 8 * DIGEST_WORDS]);
        assert_eq!(decode(&extra).err(), Some("trailing proof data"));
    }

    #[test]
    fn reject_malformed_objects() {
        let bytes = fixture();
        let changes: &[fn(&mut RapProof<Config>)] = &[
            |p| p.degree_bits += 1,
            |p| p.commitments.random = Cap::new(vec![[0; DIGEST_WORDS]]),
            |p| p.opened_values.main_local.clear(),
            |p| p.opened_values.quotient_chunks[0].clear(),
            |p| p.opening_proof.0[1][0].truncate(1),
            |p| p.opening_proof.0[2][0][1].clear(),
            |p| p.opening_proof.1.commit_phase_commits[0] = Cap::new(vec![[0; DIGEST_WORDS]]),
            |p| p.opening_proof.1.commit_pow_witnesses.clear(),
            |p| p.opening_proof.1.final_poly.clear(),
            |p| p.opening_proof.1.input_openings[0].opened_values.clear(),
            |p| p.opening_proof.1.input_openings[1].opened_values[0][0].clear(),
            |p| p.opening_proof.1.input_openings[2].opening_proof.0[0][0].clear(),
            |p| {
                p.opening_proof.1.input_openings[3]
                    .opening_proof
                    .1
                    .sibling_hashes
                    .truncate(1)
            },
            |p| p.opening_proof.1.commit_phase_openings[0].sibling_values[0].clear(),
            |p| {
                p.opening_proof.1.commit_phase_openings[0]
                    .opening_proof
                    .0
                    .clear()
            },
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut proof = decode(&bytes).unwrap();
            change(&mut proof);
            assert!(encode(&proof).is_err(), "accepted shape mutation {i}");
        }
    }
}
