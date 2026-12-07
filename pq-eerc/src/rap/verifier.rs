use p3_challenger::{CanObserve, FieldChallenger};
use p3_commit::{
    CommitmentOpening, MatrixOpening, Pcs, PointOpening, PolynomialSpace, UnivariateStarkPcs,
};
use p3_field::{BasedVectorSpace, Field};
use p3_uni_stark::{
    Domain, PcsError, StarkGenericConfig, Val, recompose_quotient_from_chunks, validate_degree_bits,
};

use super::prover::{RapProof, observe_instance};
use super::{RapAir, RapConstraintFolder, RapEvalContext, compose_extension_columns};

#[derive(Debug)]
pub enum VerificationError<PcsErr>
where
    PcsErr: core::fmt::Debug,
{
    InvalidProofShape,
    InvalidOpeningArgument(PcsErr),
    OodEvaluationMismatch,
    OodPointInDomain,
    NextPointUnavailable,
}

fn ood_next_point<SC: StarkGenericConfig>(
    trace_domain: Domain<SC>,
    zeta: SC::Challenge,
) -> Result<SC::Challenge, VerificationError<PcsError<SC>>> {
    if trace_domain.vanishing_poly_at_point(zeta).is_zero() {
        return Err(VerificationError::OodPointInDomain);
    }
    trace_domain
        .next_point(zeta)
        .ok_or(VerificationError::NextPointUnavailable)
}

pub fn verify<SC, A, F>(
    config: &SC,
    air: &A,
    proof: &RapProof<SC>,
    public_values: &[Val<SC>],
    derive_public_challenges: F,
) -> Result<(), VerificationError<PcsError<SC>>>
where
    SC: StarkGenericConfig,
    A: RapAir<SC>,
    F: FnOnce(SC::Challenge) -> Vec<SC::Challenge>,
{
    if !SC::Pcs::ZK || public_values.len() != air.num_public_values() {
        return Err(VerificationError::InvalidProofShape);
    }

    let pcs = config.pcs();
    let (log_degree, committed_degree) = validate_degree_bits(
        None,
        proof.degree_bits,
        config.is_zk(),
        pcs.log_min_trace_height(),
        pcs.log_max_trace_height(),
    )
    .map_err(|_| VerificationError::InvalidProofShape)?;
    let commit_domain = pcs.natural_domain_for_degree(committed_degree);
    let trace_domain = pcs.natural_domain_for_degree(1 << log_degree);

    let num_q_chunks = air.quotient_chunks();
    let aux_flat_width = air.aux_width() * SC::Challenge::DIMENSION;
    let o = &proof.opened_values;
    let valid_shape = o.main_local.len() == air.width()
        && o.main_next.len() == air.width()
        && o.aux_local_flat.len() == aux_flat_width
        && o.aux_next_flat.len() == aux_flat_width
        && o.quotient_chunks.len() == num_q_chunks
        && o.quotient_chunks
            .iter()
            .all(|chunk| chunk.len() == SC::Challenge::DIMENSION)
        && o.random.len() == SC::Challenge::DIMENSION;
    if !valid_shape {
        return Err(VerificationError::InvalidProofShape);
    }

    let mut challenger = config.initialise_challenger();
    observe_instance(
        &mut challenger,
        air,
        proof.degree_bits,
        log_degree,
        public_values,
    );
    challenger.observe(proof.commitments.main.clone());

    let gamma = challenger.sample_algebra_element();
    let expected_public_challenges = derive_public_challenges(gamma);
    if expected_public_challenges.len() != air.num_public_challenges() {
        return Err(VerificationError::InvalidProofShape);
    }

    challenger.observe(proof.commitments.aux.clone());
    challenger.observe_algebra_slice(&expected_public_challenges);

    let alpha = challenger.sample_algebra_element();
    challenger.observe(proof.commitments.quotient_chunks.clone());
    challenger.observe(proof.commitments.random.clone());

    let zeta = challenger.sample_algebra_element();
    let zeta_next = ood_next_point::<SC>(trace_domain, zeta)?;

    let quotient_size = trace_domain
        .size()
        .checked_mul(num_q_chunks)
        .ok_or(VerificationError::InvalidProofShape)?;
    let quotient_domain = commit_domain
        .try_create_disjoint_domain(quotient_size)
        .filter(|domain| domain.size() == quotient_size)
        .ok_or(VerificationError::InvalidProofShape)?;
    let quotient_chunk_domains = quotient_domain.split_domains(num_q_chunks);

    let c = &proof.commitments;
    let at = |point, values: &[SC::Challenge]| PointOpening {
        point,
        values: values.to_vec(),
    };
    // Each quotient chunk also has trace height before the PCS doubles it for hiding.
    let matrix = |points| MatrixOpening {
        domain: commit_domain,
        points,
    };
    let commitments_to_verify = vec![
        CommitmentOpening {
            commitment: c.random.clone(),
            matrices: vec![matrix(vec![at(zeta, &o.random)])],
        },
        CommitmentOpening {
            commitment: c.main.clone(),
            matrices: vec![matrix(vec![
                at(zeta, &o.main_local),
                at(zeta_next, &o.main_next),
            ])],
        },
        CommitmentOpening {
            commitment: c.aux.clone(),
            matrices: vec![matrix(vec![
                at(zeta, &o.aux_local_flat),
                at(zeta_next, &o.aux_next_flat),
            ])],
        },
        CommitmentOpening {
            commitment: c.quotient_chunks.clone(),
            matrices: o
                .quotient_chunks
                .iter()
                .map(|values| matrix(vec![at(zeta, values)]))
                .collect(),
        },
    ];

    pcs.verify(commitments_to_verify, &proof.opening_proof, &mut challenger)
        .map_err(VerificationError::InvalidOpeningArgument)?;

    let quotient = recompose_quotient_from_chunks::<SC>(
        &quotient_chunk_domains,
        &proof.opened_values.quotient_chunks,
        zeta,
    );
    let aux_local = compose_extension_columns::<SC>(&o.aux_local_flat);
    let aux_next = compose_extension_columns::<SC>(&o.aux_next_flat);
    let selectors = trace_domain.selectors_at_point(zeta);
    let mut folder = RapConstraintFolder::<SC>::new(
        &o.main_local,
        &o.main_next,
        &aux_local,
        &aux_next,
        public_values,
        RapEvalContext {
            gamma,
            public_challenges: &expected_public_challenges,
        },
        selectors.is_first_row,
        selectors.is_last_row,
        selectors.is_transition,
        alpha,
    );
    air.eval(&mut folder);
    if folder.accumulator() * selectors.inv_vanishing != quotient {
        return Err(VerificationError::OodEvaluationMismatch);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use p3_field::PrimeCharacteristicRing;

    use super::*;
    use crate::config::{Challenge, Config, Val};

    #[test]
    fn ood_points() {
        let domain = Domain::<Config>::new(Val::ONE, 3).unwrap();
        for point in domain.iter() {
            assert!(matches!(
                ood_next_point::<Config>(domain, Challenge::from(point)),
                Err(VerificationError::OodPointInDomain)
            ));
        }
        let outside = Challenge::from(Val::GENERATOR);
        assert_eq!(
            ood_next_point::<Config>(domain, outside).unwrap(),
            outside * domain.subgroup_generator()
        );
    }
}
