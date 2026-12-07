use p3_challenger::{CanObserve, FieldChallenger};
use p3_commit::{OpeningRequest, Pcs, PolynomialSpace, UnivariateStarkPcs};
use p3_field::{BasedVectorSpace, PrimeCharacteristicRing};
use p3_matrix::Matrix;
use p3_matrix::dense::RowMajorMatrix;
use p3_uni_stark::{Com, Domain, PcsProverError, ProvingError, StarkGenericConfig, Val};

use super::{RapAir, RapConstraintFolder, RapEvalContext, reconstitute_extension_matrix};

type PcsProof<SC> = <<SC as StarkGenericConfig>::Pcs as Pcs<
    <SC as StarkGenericConfig>::Challenge,
    <SC as StarkGenericConfig>::Challenger,
>>::Proof;

pub struct RapProof<SC: StarkGenericConfig> {
    pub commitments: RapCommitments<Com<SC>>,
    pub opened_values: RapOpenedValues<SC::Challenge>,
    pub opening_proof: PcsProof<SC>,
    pub degree_bits: usize,
}

pub struct RapCommitments<Com> {
    pub main: Com,
    pub aux: Com,
    pub quotient_chunks: Com,
    pub random: Com,
}

pub struct RapOpenedValues<Challenge> {
    pub main_local: Vec<Challenge>,
    pub main_next: Vec<Challenge>,
    pub aux_local_flat: Vec<Challenge>,
    pub aux_next_flat: Vec<Challenge>,
    pub quotient_chunks: Vec<Vec<Challenge>>,
    pub random: Vec<Challenge>,
}

pub struct Round2Trace<SC: StarkGenericConfig> {
    pub trace: RowMajorMatrix<SC::Challenge>,
    pub public_challenges: Vec<SC::Challenge>,
}

pub(crate) fn observe_instance<SC, A>(
    challenger: &mut SC::Challenger,
    air: &A,
    log_ext_degree: usize,
    log_degree: usize,
    public_values: &[Val<SC>],
) where
    SC: StarkGenericConfig,
    A: RapAir<SC>,
{
    let shape = [
        log_ext_degree,
        log_degree,
        air.width(),
        air.aux_width(),
        air.num_public_values(),
        air.num_public_challenges(),
        air.quotient_chunks(),
        SC::Challenge::DIMENSION,
    ];
    challenger.observe_slice(&shape.map(Val::<SC>::from_usize));
    challenger.observe_slice(public_values);
}

fn quotient_values<SC, A>(
    air: &A,
    public_values: &[Val<SC>],
    context: RapEvalContext<'_, SC::Challenge>,
    domains: (Domain<SC>, Domain<SC>),
    main_on_quotient: &RowMajorMatrix<Val<SC>>,
    aux_on_quotient: &RowMajorMatrix<SC::Challenge>,
    alpha: SC::Challenge,
) -> Vec<SC::Challenge>
where
    SC: StarkGenericConfig,
    A: RapAir<SC>,
{
    let (trace_domain, quotient_domain) = domains;
    let quotient_size = quotient_domain.size();
    let next_step = quotient_size / trace_domain.size();
    let selectors = trace_domain.selectors_on_coset(quotient_domain);

    (0..quotient_size)
        .map(|row_idx| {
            let next_idx = (row_idx + next_step) % quotient_size;
            let lift = |i| {
                main_on_quotient
                    .row_slice(i)
                    .unwrap()
                    .iter()
                    .copied()
                    .map(SC::Challenge::from)
                    .collect::<Vec<_>>()
            };
            let (main_local, main_next) = (lift(row_idx), lift(next_idx));
            let aux_local = aux_on_quotient.row_slice(row_idx).unwrap();
            let aux_next = aux_on_quotient.row_slice(next_idx).unwrap();
            let mut folder = RapConstraintFolder::<SC>::new(
                &main_local,
                &main_next,
                &aux_local,
                &aux_next,
                public_values,
                context,
                SC::Challenge::from(selectors.is_first_row[row_idx]),
                SC::Challenge::from(selectors.is_last_row[row_idx]),
                SC::Challenge::from(selectors.is_transition[row_idx]),
                alpha,
            );
            air.eval(&mut folder);

            folder.accumulator() * SC::Challenge::from(selectors.inv_vanishing[row_idx])
        })
        .collect()
}

pub fn prove<SC, A, F>(
    config: &SC,
    air: &A,
    main_trace: RowMajorMatrix<Val<SC>>,
    public_values: &[Val<SC>],
    build_round2: F,
) -> Result<RapProof<SC>, ProvingError<PcsProverError<SC>>>
where
    SC: StarkGenericConfig,
    A: RapAir<SC>,
    F: FnOnce(SC::Challenge) -> Round2Trace<SC>,
{
    assert!(SC::Pcs::ZK, "eERC requires a hiding PCS");
    assert_eq!(
        public_values.len(),
        air.num_public_values(),
        "unexpected number of base-field public values",
    );
    assert_eq!(
        main_trace.width(),
        air.width(),
        "main trace width does not match the AIR",
    );

    let degree = main_trace.height();
    assert!(
        degree.is_power_of_two(),
        "expected a power-of-two trace height"
    );
    let log_degree = degree.ilog2() as usize;
    let log_ext_degree = log_degree + config.is_zk();

    let pcs = config.pcs();
    let trace_domain = pcs.natural_domain_for_degree(degree);
    let commit_domain = pcs.natural_domain_for_degree(degree * (config.is_zk() + 1));

    let mut challenger = config.initialise_challenger();
    observe_instance(
        &mut challenger,
        air,
        log_ext_degree,
        log_degree,
        public_values,
    );

    let (main_commit, main_data) = pcs
        .commit([(commit_domain, main_trace)])
        .map_err(|source| ProvingError::Pcs {
            phase: "main trace commitment",
            source,
        })?;
    challenger.observe(main_commit.clone());

    let gamma = challenger.sample_algebra_element();

    let round2 = build_round2(gamma);
    assert_eq!(
        round2.trace.height(),
        degree,
        "round-2 trace height must match the main trace height",
    );
    assert_eq!(
        round2.trace.width(),
        air.aux_width(),
        "round-2 trace width does not match the AIR",
    );
    assert_eq!(
        round2.public_challenges.len(),
        air.num_public_challenges(),
        "unexpected number of post-gamma public values",
    );

    let (aux_commit, aux_data) = pcs
        .commit([(commit_domain, round2.trace.flatten_to_base())])
        .map_err(|source| ProvingError::Pcs {
            phase: "auxiliary trace commitment",
            source,
        })?;
    challenger.observe(aux_commit.clone());
    challenger.observe_algebra_slice(&round2.public_challenges);

    let alpha = challenger.sample_algebra_element();

    let num_quotient_chunks = air.quotient_chunks();
    let quotient_domain = commit_domain.create_disjoint_domain(degree * num_quotient_chunks);

    let main_on_quotient = pcs
        .get_evaluations_on_domain(&main_data, 0, quotient_domain)
        .to_row_major_matrix();
    let aux_on_quotient = reconstitute_extension_matrix::<SC>(
        pcs.get_evaluations_on_domain(&aux_data, 0, quotient_domain)
            .to_row_major_matrix(),
        air.aux_width(),
    );
    let quotient_values = quotient_values(
        air,
        public_values,
        RapEvalContext {
            gamma,
            public_challenges: &round2.public_challenges,
        },
        (trace_domain, quotient_domain),
        &main_on_quotient,
        &aux_on_quotient,
        alpha,
    );
    let quotient_flat = RowMajorMatrix::new_col(quotient_values).flatten_to_base();
    let (quotient_commit, quotient_data) = pcs
        .commit_quotient(quotient_domain, quotient_flat, num_quotient_chunks)
        .map_err(|source| ProvingError::Pcs {
            phase: "quotient commitment",
            source,
        })?;
    challenger.observe(quotient_commit.clone());

    let (random_commit, random_data) = pcs
        .get_opt_randomization_poly_commitment([commit_domain])
        .map_err(|source| ProvingError::Pcs {
            phase: "randomization commitment",
            source,
        })?
        .expect("a hiding PCS supplies a randomization commitment");
    challenger.observe(random_commit.clone());

    let zeta = challenger.sample_algebra_element();
    let zeta_next = trace_domain
        .next_point(zeta)
        .expect("trace domain must support next_point");

    let rounds = vec![
        OpeningRequest {
            prover_data: &random_data,
            points: vec![vec![zeta]],
        },
        OpeningRequest {
            prover_data: &main_data,
            points: vec![vec![zeta, zeta_next]],
        },
        OpeningRequest {
            prover_data: &aux_data,
            points: vec![vec![zeta, zeta_next]],
        },
        OpeningRequest {
            prover_data: &quotient_data,
            points: vec![vec![zeta]; num_quotient_chunks],
        },
    ];
    let (opened_values, opening_proof) =
        pcs.open(rounds, &mut challenger)
            .map_err(|source| ProvingError::Pcs {
                phase: "opening",
                source,
            })?;
    let [random, main, aux, quotient] = opened_values.as_slice() else {
        unreachable!("eERC opens four PCS batches")
    };

    Ok(RapProof {
        commitments: RapCommitments {
            main: main_commit,
            aux: aux_commit,
            quotient_chunks: quotient_commit,
            random: random_commit,
        },
        opened_values: RapOpenedValues {
            main_local: main[0][0].clone(),
            main_next: main[0][1].clone(),
            aux_local_flat: aux[0][0].clone(),
            aux_next_flat: aux[0][1].clone(),
            quotient_chunks: quotient.iter().map(|chunk| chunk[0].clone()).collect(),
            random: random[0][0].clone(),
        },
        opening_proof,
        degree_bits: log_ext_degree,
    })
}

#[cfg(test)]
mod tests {
    use p3_fri::HidingFriProverError;

    use super::*;
    use crate::TransferAir;
    use crate::config::{Val, prover_config};

    #[test]
    fn hiding_budget_error() {
        let config = prover_config().unwrap();
        let trace = RowMajorMatrix::new_row(Val::zero_vec(TransferAir.width()));
        let public = Val::zero_vec(TransferAir.num_public_values());
        let result = prove(&config, &TransferAir, trace, &public, |_| unreachable!());
        assert!(matches!(
            result,
            Err(ProvingError::Pcs {
                phase: "main trace commitment",
                source: HidingFriProverError::HidingBudgetExceeded { mask_height: 1, .. },
            })
        ));
    }
}
