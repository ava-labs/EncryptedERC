use std::time::{Duration, Instant};

use pq_eerc::wallet::{KeyPair, add, fund, prepare_transfer};
use pq_eerc::{Ciphertext, Context, Error, MAX_AMOUNT, prove, verify};

fn median<T: Ord + Copy>(values: &mut [T]) -> T {
    values.sort_unstable();
    values[values.len() / 2]
}

fn ms(t: Duration) -> f64 {
    t.as_secs_f64() * 1000.0
}

fn main() -> Result<(), Error> {
    let runs = std::env::args()
        .nth(1)
        .map(|s| s.parse::<usize>())
        .transpose()
        .map_err(|_| "expected positive odd sample count")?
        .unwrap_or(5);
    if runs == 0 || runs.is_multiple_of(2) {
        return Err("expected positive odd sample count");
    }
    let [sender, receiver, auditor] = std::array::from_fn(|_| KeyPair::generate());
    let context = Context {
        chain_id: {
            let mut n = [0; 32];
            n[24..].copy_from_slice(&43114u64.to_be_bytes());
            n
        },
        contract: [1; 20],
        sender: [2; 20],
        receiver: [3; 20],
        auditor: [4; 20],
        ..Default::default()
    };
    let balance = MAX_AMOUNT - 123;
    let first = u64::from(u32::MAX);
    let old = add(
        &fund(sender.public_key(), first)?,
        &fund(sender.public_key(), balance - first)?,
    )?;
    let amount = MAX_AMOUNT - 1000;
    let mut ws = Vec::new();
    let mut ps = Vec::new();
    let mut vs = Vec::new();
    let mut sizes = Vec::new();
    let mut payload_gas = Vec::new();
    for i in 1..=runs {
        let t = Instant::now();
        let (st, witness) = prepare_transfer(
            context.clone(),
            &old,
            &sender,
            receiver.public_key(),
            auditor.public_key(),
            amount,
        )?;
        ws.push(t.elapsed());
        let t = Instant::now();
        let bytes = prove(&st, &witness)?;
        ps.push(t.elapsed());
        let t = Instant::now();
        verify(&st, &bytes)?;
        vs.push(t.elapsed());
        sizes.push(bytes.len());
        let outputs = [&st.change, &st.credit, &st.audit];
        let calldata_charge =
            |payload: &[u8]| payload.len() * 16 - 12 * payload.iter().filter(|&&b| b == 0).count();
        let mut gas = calldata_charge(&bytes);
        for output in outputs {
            gas += calldata_charge(&output.to_bytes()?);
        }
        payload_gas.push(gas);
        if sender.decrypt(&st.change)? != balance - amount
            || receiver.decrypt(&st.credit)? != amount
            || auditor.decrypt(&st.audit)? != amount
        {
            return Err("decryption mismatch");
        }
        println!(
            "run={i} witness_ms={:.2} prove_encode_ms={:.2} decode_verify_ms={:.2} proof_bytes={}",
            ms(ws[i - 1]),
            ms(ps[i - 1]),
            ms(vs[i - 1]),
            sizes[i - 1]
        );
    }
    println!(
        "median witness_ms={:.2} prove_encode_ms={:.2} decode_verify_ms={:.2} proof_bytes={}",
        ms(median(&mut ws)),
        ms(median(&mut ps)),
        ms(median(&mut vs)),
        median(&mut sizes)
    );
    println!(
        "new_ciphertext_bytes={} all_key_and_ciphertext_bytes={}",
        3 * Ciphertext::PACKED_BYTES,
        7 * Ciphertext::PACKED_BYTES
    );
    println!(
        "median_proof_plus_new_ciphertexts_calldata_gas_4_16={}",
        median(&mut payload_gas)
    );
    Ok(())
}
