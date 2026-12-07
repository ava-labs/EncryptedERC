use p3_air::{ExtensionBuilder, WindowAccess};
use p3_field::{PrimeCharacteristicRing, PrimeField64};
use p3_matrix::dense::RowMajorMatrix;

use crate::config::{Challenge, Config, Val};
use crate::rap::{RapAir, RapFieldBuilder, Round2Trace};
use crate::{AMOUNT_BITS, N};

const SECRET: usize = 0;
const KEY_NOISE: usize = 1;
const BALANCE_NOISE: usize = 2;
const CHANGE_U: usize = 3;
const CREDIT_U: usize = 6;
const AUDITOR_U: usize = 9;
const KEY_Q: usize = 12;
const BALANCE_Q: usize = 13;
const CHANGE_Q: usize = 14;
const CREDIT_Q: usize = 16;
const AUDITOR_Q: usize = 18;
const POLYS: usize = 20;
const PUBLIC: usize = 16;

const FRESH: [usize; 7] = [
    KEY_NOISE,
    CHANGE_U + 1,
    CHANGE_U + 2,
    CREDIT_U + 1,
    CREDIT_U + 2,
    AUDITOR_U + 1,
    AUDITOR_U + 2,
];
const SMALL: NoiseRange = NoiseRange::new(19, 39, 3);
const BALANCE: NoiseRange = NoiseRange::new(1 << 30, 1 << 31, 19);
const BALANCE_DIGITS: usize = POLYS + FRESH.len() * SMALL.trits;
const CLOCK: usize = BALANCE_DIGITS + BALANCE.trits;
const ACTIVE: usize = CLOCK + 1;
const PREFIX: usize = ACTIVE + 1;
const WIDTH: usize = PREFIX + 3;

struct NoiseRange {
    bias: u64,
    trits: usize,
    shift: u64,
}

impl NoiseRange {
    const fn new(bias: u64, size: u64, trits: usize) -> Self {
        let block = 3u64.pow(trits as u32);
        assert!(block < size && size <= 2 * block);
        Self {
            bias,
            trits,
            shift: size - block,
        }
    }

    // Two overlapping blocks of 3^k values give the exact range. The units trit is implicit.
    fn write(&self, coeff: Val, digits: &mut [Val]) {
        let normalized = (coeff + Val::from_u64(self.bias)).as_canonical_u64();
        let upper = normalized >= self.shift;
        digits[0] = Val::from_bool(upper);
        let mut high = (normalized - u64::from(upper) * self.shift) / 3;
        for trit in &mut digits[1..] {
            *trit = Val::from_u64(high % 3);
            high /= 3;
        }
    }

    fn eval<AB: RapFieldBuilder<Config>>(
        &self,
        builder: &mut AB,
        coeff: Challenge,
        digits: &[Challenge],
    ) {
        let upper = digits[0];
        builder.assert_zero_ext(binary(upper));
        let mut high = Challenge::ZERO;
        for &trit in digits[1..].iter().rev() {
            builder.assert_zero_ext(ternary(trit));
            high = high.double() + high + trit;
        }
        let units = coeff + Val::from_u64(self.bias)
            - upper * Val::from_u64(self.shift)
            - (high.double() + high);
        builder.assert_zero_ext(ternary(units));
    }
}

fn binary(value: Challenge) -> Challenge {
    value * (value - Challenge::ONE)
}

fn ternary(value: Challenge) -> Challenge {
    binary(value) * (value - Challenge::TWO)
}

pub(crate) struct TransferAir;

pub(crate) struct TraceWitness {
    pub(crate) polys: Vec<Vec<Val>>,
    pub(crate) balance: u64,
    pub(crate) amount: u64,
}

impl TraceWitness {
    fn check_shape(&self) {
        assert_eq!(self.polys.len(), POLYS);
        assert!(self.polys.iter().all(|poly| poly.len() == N));
    }

    pub(crate) fn main_trace(&self) -> RowMajorMatrix<Val> {
        self.check_shape();
        let amounts = [
            self.balance,
            self.amount,
            self.balance.saturating_sub(self.amount),
        ];
        let mut values = vec![Val::ZERO; N * WIDTH];
        for (i, row) in values.chunks_exact_mut(WIDTH).enumerate() {
            let degree = N - 1 - i;
            for (dest, poly) in row[..POLYS].iter_mut().zip(&self.polys) {
                *dest = poly[degree];
            }
            for (j, poly) in FRESH.into_iter().enumerate() {
                let start = POLYS + j * SMALL.trits;
                SMALL.write(row[poly], &mut row[start..start + SMALL.trits]);
            }
            BALANCE.write(row[BALANCE_NOISE], &mut row[BALANCE_DIGITS..CLOCK]);
            row[CLOCK] = Val::from_usize(i);
            if degree < AMOUNT_BITS {
                row[ACTIVE] = Val::ONE;
                for (prefix, value) in row[PREFIX..].iter_mut().zip(amounts) {
                    *prefix = Val::from_u64(value >> degree);
                }
            }
        }
        RowMajorMatrix::new(values, WIDTH)
    }

    pub(crate) fn round2(&self, gamma: Challenge, public: Vec<Challenge>) -> Round2Trace<Config> {
        self.check_shape();
        assert_eq!(public.len(), PUBLIC);
        let mut values = Vec::with_capacity(N * POLYS);
        let mut acc = [Challenge::ZERO; POLYS];
        for degree in (0..N).rev() {
            for (value, poly) in acc.iter_mut().zip(&self.polys) {
                *value = *value * gamma + poly[degree];
            }
            values.extend_from_slice(&acc);
        }
        Round2Trace {
            trace: RowMajorMatrix::new(values, POLYS),
            public_challenges: public,
        }
    }
}

impl RapAir<Config> for TransferAir {
    fn width(&self) -> usize {
        WIDTH
    }

    fn aux_width(&self) -> usize {
        POLYS
    }

    fn num_public_values(&self) -> usize {
        32
    }

    fn num_public_challenges(&self) -> usize {
        PUBLIC
    }

    fn max_constraint_degree(&self) -> usize {
        3
    }

    fn eval<AB: RapFieldBuilder<Config>>(&self, builder: &mut AB) {
        let main = builder.main();
        let row = main.current_slice();
        let next = main.next_slice();
        let aux = builder.aux();
        let acc = aux.current_slice();
        let acc_next = aux.next_slice();
        let context = builder.rap_context();
        let gamma = context.gamma;
        let [
            encoding,
            sp0,
            sp1,
            rp0,
            rp1,
            ap0,
            ap1,
            bc0,
            bc1,
            sc0,
            sc1,
            rc0,
            rc1,
            ac0,
            ac1,
            phi,
        ]: [Challenge; PUBLIC] = context
            .public_challenges
            .try_into()
            .expect("public evaluations");

        for poly in [SECRET, CHANGE_U, CREDIT_U, AUDITOR_U] {
            builder.assert_zero_ext(ternary(row[poly] + Challenge::ONE));
        }
        for (j, poly) in FRESH.into_iter().enumerate() {
            let start = POLYS + j * SMALL.trits;
            SMALL.eval(builder, row[poly], &row[start..start + SMALL.trits]);
        }
        BALANCE.eval(builder, row[BALANCE_NOISE], &row[BALANCE_DIGITS..CLOCK]);

        let mut first = builder.when_first_row();
        first.assert_zero_ext(row[CLOCK]);
        first.assert_zero_ext(row[ACTIVE]);
        for i in 0..POLYS {
            first.assert_eq_ext(acc[i], row[i]);
        }

        for &prefix in &row[PREFIX..] {
            builder.assert_zero_ext((Challenge::ONE - row[ACTIVE]) * prefix);
        }
        let [balance, amount, change] = [row[PREFIX], row[PREFIX + 1], row[PREFIX + 2]];
        // For each high-bit prefix the missing low bits can contribute only a single carry.
        builder.assert_zero_ext(binary(balance - amount - change));
        let mut step = builder.when_transition();
        step.assert_eq_ext(next[CLOCK], row[CLOCK] + Challenge::ONE);
        step.assert_zero_ext(
            (next[CLOCK] - Val::from_usize(N - AMOUNT_BITS)) * (next[ACTIVE] - row[ACTIVE]),
        );
        for i in PREFIX..WIDTH {
            step.assert_zero_ext(binary(next[i] - row[i].double()));
        }
        for i in 0..POLYS {
            step.assert_eq_ext(acc_next[i], acc[i] * gamma + next[i]);
        }

        let mut last = builder.when_last_row();
        last.assert_eq_ext(row[CLOCK], Challenge::from_usize(N - 1));
        last.assert_one_ext(row[ACTIVE]);
        last.assert_eq_ext(balance, amount + change);
        last.assert_eq_ext(sp0 + sp1 * acc[SECRET] + acc[KEY_NOISE], phi * acc[KEY_Q]);
        last.assert_eq_ext(
            bc0 + bc1 * acc[SECRET] - encoding * balance - acc[BALANCE_NOISE],
            phi * acc[BALANCE_Q],
        );
        let change = encoding * change;
        let amount = encoding * amount;
        for (p0, p1, c0, c1, msg, u, q) in [
            (sp0, sp1, sc0, sc1, change, CHANGE_U, CHANGE_Q),
            (rp0, rp1, rc0, rc1, amount, CREDIT_U, CREDIT_Q),
            (ap0, ap1, ac0, ac1, amount, AUDITOR_U, AUDITOR_Q),
        ] {
            last.assert_eq_ext(p0 * acc[u] + msg + acc[u + 1] - c0, phi * acc[q]);
            last.assert_eq_ext(p1 * acc[u] + acc[u + 2] - c1, phi * acc[q + 1]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rap::{RapConstraintFolder, RapEvalContext};
    use crate::wallet::{KeyPair, add, fund, prepare_transfer};
    use crate::{Context, MAX_AMOUNT};
    use p3_field::BasedVectorSpace;

    fn row_holds(
        main: &RowMajorMatrix<Val>,
        aux: &Round2Trace<Config>,
        gamma: Challenge,
        i: usize,
    ) -> bool {
        let next = (i + 1) % N;
        let row = |r: usize| {
            std::array::from_fn::<_, WIDTH, _>(|j| Challenge::from(main.values[r * WIDTH + j]))
        };
        let aux_row = |r: usize| &aux.trace.values[r * POLYS..(r + 1) * POLYS];
        let (local, following) = (row(i), row(next));
        let mut folder = RapConstraintFolder::<Config>::new(
            &local,
            &following,
            aux_row(i),
            aux_row(next),
            &[Val::ZERO; 32],
            RapEvalContext {
                gamma,
                public_challenges: &aux.public_challenges,
            },
            Challenge::from_bool(i == 0),
            Challenge::from_bool(next == 0),
            Challenge::from_bool(next != 0),
            gamma + Challenge::TWO,
        );
        TransferAir.eval(&mut folder);
        folder.accumulator() == Challenge::ZERO
    }

    fn gamma() -> Challenge {
        Challenge::from_basis_coefficients_fn(|i| Val::from_usize(i + 2))
    }

    #[test]
    fn transfer_constraints() {
        let sender = KeyPair::generate();
        let receiver = KeyPair::generate();
        let auditor = KeyPair::generate();
        let balance = add(
            &fund(sender.public_key(), MAX_AMOUNT - 1).unwrap(),
            &fund(sender.public_key(), 1).unwrap(),
        )
        .unwrap();
        let (statement, witness) = prepare_transfer(
            Context::default(),
            &balance,
            &sender,
            receiver.public_key(),
            auditor.public_key(),
            (1 << 32) + 1,
        )
        .unwrap();
        assert_eq!(witness.0.balance, MAX_AMOUNT);
        let g = gamma();
        let main = witness.0.main_trace();
        let mut aux = witness.0.round2(g, statement.evaluations(g));
        for i in 0..N {
            assert!(row_holds(&main, &aux, g, i), "row {i}");
        }
        for j in 0..PUBLIC {
            aux.public_challenges[j] += Challenge::ONE;
            assert!(!row_holds(&main, &aux, g, N - 1), "public {j}");
            aux.public_challenges[j] -= Challenge::ONE;
        }
    }

    #[test]
    fn coefficient_ranges() {
        let witness = TraceWitness {
            polys: vec![vec![Val::ZERO; N]; POLYS],
            balance: 0,
            amount: 0,
        };
        let g = gamma();
        let mut main = witness.main_trace();
        let aux = witness.round2(g, vec![Challenge::ZERO; PUBLIC]);
        let i = N / 2;
        let mut check = |poly, range: &NoiseRange, start, x, valid| {
            let row = &mut main.values[i * WIDTH..(i + 1) * WIDTH];
            let coeff = Val::from_i64(x);
            row[poly] = coeff;
            range.write(coeff, &mut row[start..start + range.trits]);
            assert_eq!(row_holds(&main, &aux, g, i), valid, "poly {poly}, {x}");
        };
        for (j, poly) in FRESH.into_iter().enumerate() {
            for x in (-20..=20).chain([0]) {
                check(
                    poly,
                    &SMALL,
                    POLYS + j * SMALL.trits,
                    x,
                    x.abs_diff(0) <= 19,
                );
            }
        }
        for x in [-(1 << 30) - 1, -(1 << 30), (1 << 30) - 1, 1 << 30, 0] {
            check(
                BALANCE_NOISE,
                &BALANCE,
                BALANCE_DIGITS,
                x,
                (-(1 << 30)..1 << 30).contains(&x),
            );
        }
        for poly in [SECRET, CHANGE_U, CREDIT_U, AUDITOR_U] {
            for x in [-2, -1, 0, 1, 2, 0] {
                main.values[i * WIDTH + poly] = Val::from_i64(x);
                assert_eq!(row_holds(&main, &aux, g, i), x.abs_diff(0) <= 1);
            }
        }
    }

    #[test]
    fn scalar_ranges() {
        let mut witness = TraceWitness {
            polys: vec![vec![Val::ZERO; N]; POLYS],
            balance: 0,
            amount: 0,
        };
        let g = gamma();
        let aux = witness.round2(g, vec![Challenge::ZERO; PUBLIC]);
        for (balance, amount, valid) in [
            (0, 0, true),
            (0, 1, false),
            (0, Val::ORDER_U64, false),
            (1 << 32, 1, true),
            (MAX_AMOUNT, MAX_AMOUNT, true),
            (MAX_AMOUNT + 1, 1, false),
            (MAX_AMOUNT, MAX_AMOUNT + 1, false),
        ] {
            (witness.balance, witness.amount) = (balance, amount);
            let main = witness.main_trace();
            let end = (N - AMOUNT_BITS - 1..N).all(|i| row_holds(&main, &aux, g, i));
            assert_eq!(end, valid, "{balance}, {amount}");
        }
        (witness.balance, witness.amount) = (0, 0);
        let mut main = witness.main_trace();
        let i = N - AMOUNT_BITS - 1;
        main.values[i * WIDTH + ACTIVE] = Val::ONE;
        assert!(!row_holds(&main, &aux, g, i - 1));
        main.values[i * WIDTH + ACTIVE] = Val::ZERO;
        main.values[i * WIDTH + PREFIX] = Val::ONE;
        assert!(!row_holds(&main, &aux, g, i));

        main.values[i * WIDTH + PREFIX] = Val::ZERO;
        let change = Val::ORDER_U64 - MAX_AMOUNT;
        assert!(change <= MAX_AMOUNT);
        for (i, row) in main
            .values
            .chunks_exact_mut(WIDTH)
            .enumerate()
            .skip(N - AMOUNT_BITS)
        {
            let shift = N - 1 - i;
            row[PREFIX + 1] = Val::from_u64(MAX_AMOUNT >> shift);
            row[PREFIX + 2] = Val::from_u64(change >> shift);
        }
        // The last row balances modulo Goldilocks, but the high-bit prefixes cannot balance.
        assert!(row_holds(&main, &aux, g, N - 1));
        assert!(!row_holds(&main, &aux, g, N - 2));
    }
}
