use p3_field::{Field, PrimeCharacteristicRing, PrimeField64};

use crate::{N, Val};

pub(crate) const SLOTS: usize = 64;

pub(crate) fn slot_encoding(slot: usize) -> Vec<Val> {
    assert!(slot < SLOTS);
    let order = 3 * N;
    let omega = Val::GENERATOR.exp_u64((Val::ORDER_U64 - 1) / order as u64);
    let first_root = omega
        .powers()
        .take(order / SLOTS)
        .find(|root| root.exp_u64(SLOTS as u64) == Val::TWO)
        .expect("PN12B2 slot root");
    let omega_slots = Val::GENERATOR.exp_u64((Val::ORDER_U64 - 1) / SLOTS as u64);
    let twist = (first_root * omega_slots.exp_u64(slot as u64)).inverse();
    let mut unit = [Val::from_usize(SLOTS).inverse(); SLOTS];
    for i in 1..SLOTS {
        unit[i] = unit[i - 1] * twist;
    }

    // Beta has support only at multiples of SLOTS, so its products with the slot unit do not overlap.
    let blocks = N / SLOTS;
    (0..blocks)
        .flat_map(|i| {
            let mut beta = -Val::TWO.exp_u64((blocks - 1 - i) as u64);
            if i < blocks / 2 {
                beta += Val::TWO.exp_u64((blocks / 2 - 1 - i) as u64);
            }
            unit.map(|c| beta * c)
        })
        .collect()
}
