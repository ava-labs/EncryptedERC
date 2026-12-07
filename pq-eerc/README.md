# PQ eERC transfer

A standalone Rust crate for encrypted eERC transfers. The wallet encrypts balances and prepares witnesses with GBFV. The prover and public verifier use a single two-round Plonky3 AIR. All three live in this crate.

## Run

From `pq-eerc/`:

```sh
cargo test -r
cargo run -r
RAYON_NUM_THREADS=8 cargo run -r -F parallel
```

The benchmark runs five transfers with fresh encryption and proof randomness. It spends `MAX_AMOUNT - 1000` from two accumulated credits, verifies each serialized proof without a witness, and decrypts all three outputs to check the result.

## Transfer size

A PN12B2 ciphertext is two polynomials of 4,096 coefficients, each encoded in eight bytes: **65,536 bytes (64 KiB)**. Sender change, receiver credit and the auditor record total **196,608 bytes (192 KiB)**. When the registered keys, checkpoint and transfer context are already available, only those three ciphertexts and the proof need to be sent. A fully serialized `Statement` is 458,920 bytes, excluding the proof.

Across ten freshly generated transfers, the median proof was **325,018 bytes (317.4 KiB)**; the observed range was 319,498 to 327,466 bytes. The median proof plus three outputs was **521,626 bytes (509.4 KiB)**. Proof size varies with the authentication nodes shared by FRI queries.

Lossless transport compression gave no meaningful savings. Tested individually, all 30 output ciphertexts grew by 14 bytes with zstd level 3 and 38 bytes with gzip level 9. On proofs the median changes were increases of 22 and 118 bytes, respectively. Field coefficients and authentication hashes are already densely encoded. Truncating ciphertext coefficients changes the statement and is not lossless.

## Measured performance

Apple M3 Max, Rust 1.96.0, release build, five samples per configuration. Proving includes trace construction and proof encoding. Verification includes decoding, hashing the expected statement, deriving its public evaluations, and checking the proof.

* **Eight Rayon threads:** 4.48 ms median witness preparation, 1.057 s proving, 3.12 ms verification, and 325,162 bytes per proof. Peak memory footprint: 4.44 GiB.
* **Serial:** 5.18 ms median witness preparation, 4.940 s proving, 2.93 ms verification, and 324,298 bytes per proof. Peak memory footprint: 3.99 GiB.

The eight-thread median payload cost was 8,324,188 gas when counting 4 gas per zero byte and 16 per nonzero byte. This excludes transaction overhead and proof verification. No EVM verifier or contract is currently included.

## Transfer semantics

`wallet::prepare_transfer` takes a public context, an accepted sender balance ciphertext, the sender's keypair, registered receiver and auditor keys, and an unsigned amount in `0..=MAX_AMOUNT` (`2^63 - 1`). The Rust API accepts `u64` and rejects larger values before converting to the field. `prove` produces proof bytes. `verify` takes only the expected `Statement` and proof bytes. `Statement` and `Ciphertext` have canonical byte encoders and decoders. `KeyPair::from_parts` accepts a PN12B2 ternary secret and its matching public key.

The circuit proves that the same small secret opens the sender public key and the checkpoint balance; the balance is sufficient; and three well-formed encryptions contain:

1. The remaining balance under the sender key.
2. The amount under the receiver key, usable both as a homomorphic credit and as the receiver's readable amount record.
3. The same amount under the auditor key.

The wallet samples encryption randomness independently. The proof checks its allowed range, not how it was sampled. The sender's change also serves as its balance recovery ciphertext. To spend against an accepted historical checkpoint, apply `current_sender - checkpoint + change`, then add `credit` to the current receiver balance. Replacing the current sender balance with `change` would discard later credits. For a self transfer both updates apply to the same account.

**Amount encoding.** Each balance, credit and auditor record uses slot zero of PN12B2. All other plaintext slots are zero. The wallet checks decryption noise against that full encoding. The AIR reads 63 bits for the balance, amount and change. For each high-bit prefix, `balance - amount - change` must be zero or one; for the completed integers it must be zero. This excludes a sum that would match the balance only after reduction modulo Goldilocks.

## Proof and integration boundaries

* `src/relation.rs` uses one 4,096-row table, 65 base columns, and 20 extension-field Horner columns. Eight ring identities cover key ownership, decryption and the three encryptions. Integer range checks reuse rows; coefficient constraints enforce the exact fresh error interval `[-19, 19]` and the accumulated interval `[-2^30, 2^30 - 1]`.
* `src/config.rs` fixes a degree-five Goldilocks extension, 64x FRI blowup, 48 queries, arity eight and a final polynomial of 128 coefficients. Each proof starts from OS entropy. The hiding PCS and its commitment schemes fork independent RNG streams for masks and salts. The PCS uses five random codewords, four field-element salts, and eight grinding bits at each of the batching, fold and query stages.
* The protocol domain and the entire expected statement are bound before the evaluation challenge. The statement digest is encoded injectively as 32 little-endian 16-bit words. The prover and verifier each derive the 16 public polynomial evaluations from the statement. They enter the transcript but occupy no proof bytes, saving 640 bytes per transfer.
* `src/wire.rs` fixes trace dimensions, opening widths, salt counts, cap sizes and fold schedule in the decoder. Each commitment batch and fold round shares one pruned authentication proof across all queries.
* Settlement must authenticate the sender, participants' registered keys, active auditor epoch, asset and checkpoint, then consume the sender nonce atomically. The proof does not open the receiver's balance. To keep every account spendable, enforce a per-asset supply cap of `MAX_AMOUNT` or separately enforce recipient capacity. Ciphertext addition is field addition: once an aggregate wraps modulo Goldilocks, the resulting ciphertext cannot distinguish it from a smaller balance.

This is a proof-system prototype, not an audited payment implementation. The fixed parameters are not a proof of an end-to-end quantum security level. The wallet sampler is not constant time. Financial deployment still requires review of the GBFV parameters, the composed proof and its settlement verifier.

The two-round proof code in `src/rap/` and the slot-basis derivation in `src/encoding.rs` were adapted from code licensed under `MIT OR Apache-2.0`.
