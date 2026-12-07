use pq_eerc::wallet::{KeyPair, add, fund, prepare_transfer, sub};
use pq_eerc::{Ciphertext, Context, MAX_AMOUNT, Statement, Val, prove, verify};

fn parties() -> [KeyPair; 3] {
    std::array::from_fn(|_| KeyPair::generate())
}

#[test]
fn full_range_and_settlement() {
    let [sender, receiver, auditor] = parties();
    let b = 1u64 << 32;
    for (balance, amount, concurrent) in [
        (0, 0, 1),
        (b, b - 1, 21),
        (MAX_AMOUNT - 1, 1, 1),
        (MAX_AMOUNT, MAX_AMOUNT, 0),
    ] {
        let first = balance.min(b - 1);
        let checkpoint = add(
            &fund(sender.public_key(), first).unwrap(),
            &fund(sender.public_key(), balance - first).unwrap(),
        )
        .unwrap();
        let (st, witness) = prepare_transfer(
            Context::default(),
            &checkpoint,
            &sender,
            receiver.public_key(),
            auditor.public_key(),
            amount,
        )
        .unwrap();
        let bytes = prove(&st, &witness).unwrap();
        verify(&st, &bytes).unwrap();
        let current = add(&checkpoint, &fund(sender.public_key(), concurrent).unwrap()).unwrap();
        let after = add(&sub(&current, &st.balance).unwrap(), &st.change).unwrap();
        assert_eq!(sender.decrypt(&after), Ok(balance - amount + concurrent));
        assert_eq!(receiver.decrypt(&st.credit), Ok(amount));
        assert_eq!(auditor.decrypt(&st.audit), Ok(amount));
    }
}

#[test]
fn proof_boundary() {
    let [sender, receiver, auditor] = parties();
    let balance = fund(sender.public_key(), 11).unwrap();
    let (st, witness) = prepare_transfer(
        Context::default(),
        &balance,
        &sender,
        receiver.public_key(),
        auditor.public_key(),
        10,
    )
    .unwrap();
    let proof = prove(&st, &witness).unwrap();
    let other = prove(&st, &witness).unwrap();
    assert_ne!(proof, other);
    let packed = st.to_bytes().unwrap();
    assert_eq!(packed.len(), Statement::PACKED_BYTES);
    let restored = Statement::from_bytes(&packed).unwrap();
    assert_eq!(restored, st);
    verify(&restored, &proof).unwrap();
    let mut wrong_tag = proof.clone();
    wrong_tag[..4].fill(0);
    assert!(verify(&st, &wrong_tag).is_err());
    assert!(Statement::from_bytes(&packed[1..]).is_err());
    verify(&st, &other).unwrap();
    let mutations: &[fn(&mut Statement)] = &[
        |s| s.context.chain_id[30] ^= 1,
        |s| s.context.contract[1] ^= 1,
        |s| s.context.token_id[2] ^= 1,
        |s| s.context.sender[3] ^= 1,
        |s| s.context.receiver[4] ^= 1,
        |s| s.context.auditor[5] ^= 1,
        |s| s.context.auditor_epoch += 1,
        |s| s.context.spend_nonce += 1,
        |s| s.context.checkpoint_index += 1,
        |s| s.keys.sender.c1[32] += Val::new(1),
        |s| std::mem::swap(&mut s.keys.receiver, &mut s.keys.auditor),
        |s| s.balance.c0[420] += Val::new(1),
        |s| s.change.c0[103] += Val::new(1),
        |s| s.credit.c1[4095] += Val::new(1),
        |s| s.audit.c1[0] += Val::new(1),
        |s| {
            s.keys.auditor.c0.pop();
        },
    ];
    for (i, mutate) in mutations.iter().enumerate() {
        let mut altered = st.clone();
        mutate(&mut altered);
        assert!(prove(&altered, &witness).is_err(), "witness mismatch {i}");
        assert!(verify(&altered, &proof).is_err(), "statement mutation {i}");
    }
    for offset in [0, 4, proof.len() / 2, proof.len() - 1] {
        let mut altered = proof.clone();
        altered[offset] ^= 1;
        assert!(verify(&st, &altered).is_err(), "wire mutation {offset}");
        assert!(verify(&st, &proof[..offset]).is_err());
    }
    let mut extra = proof;
    extra.push(0);
    assert!(verify(&st, &extra).is_err());
}

#[test]
fn coefficient_encoding() {
    let key = KeyPair::generate();
    let original = fund(key.public_key(), MAX_AMOUNT).unwrap();
    let mut bytes = original.to_bytes().unwrap();
    assert_eq!(bytes.len(), Ciphertext::PACKED_BYTES);
    assert_eq!(Ciphertext::from_bytes(&bytes), Ok(original));
    assert!(Ciphertext::from_bytes(&bytes[1..]).is_err());
    bytes[..8].copy_from_slice(&0xffff_ffff_0000_0001u64.to_le_bytes());
    assert!(Ciphertext::from_bytes(&bytes).is_err());
}
