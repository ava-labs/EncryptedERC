mod prover;
mod verifier;

pub(crate) use prover::{RapCommitments, RapOpenedValues, RapProof, Round2Trace, prove};
pub(crate) use verifier::verify;

use p3_air::{AirBuilder, ExtensionBuilder, RowWindow, WindowAccess};
use p3_field::{BasedVectorSpace, PrimeCharacteristicRing};
use p3_matrix::dense::RowMajorMatrix;
use p3_uni_stark::{StarkGenericConfig, Val};

#[derive(Clone, Copy, Debug)]
pub struct RapEvalContext<'a, Challenge> {
    pub gamma: Challenge,
    pub public_challenges: &'a [Challenge],
}

pub trait RapAirBuilder: ExtensionBuilder {
    type AuxWindow: WindowAccess<Self::VarEF> + Clone;

    fn aux(&self) -> Self::AuxWindow;

    fn rap_context(&self) -> RapEvalContext<'_, Self::EF>;
}

pub trait RapFieldBuilder<SC>:
    RapAirBuilder<
        F = Val<SC>,
        Expr = <SC as StarkGenericConfig>::Challenge,
        Var = <SC as StarkGenericConfig>::Challenge,
        PublicVar = Val<SC>,
        EF = <SC as StarkGenericConfig>::Challenge,
        ExprEF = <SC as StarkGenericConfig>::Challenge,
        VarEF = <SC as StarkGenericConfig>::Challenge,
    >
where
    SC: StarkGenericConfig,
{
}

impl<SC, AB> RapFieldBuilder<SC> for AB
where
    SC: StarkGenericConfig,
    AB: RapAirBuilder<
            F = Val<SC>,
            Expr = SC::Challenge,
            Var = SC::Challenge,
            PublicVar = Val<SC>,
            EF = SC::Challenge,
            ExprEF = SC::Challenge,
            VarEF = SC::Challenge,
        >,
{
}

pub trait RapAir<SC: StarkGenericConfig>: Sync {
    fn width(&self) -> usize;
    fn aux_width(&self) -> usize;
    fn num_public_values(&self) -> usize;
    fn num_public_challenges(&self) -> usize;
    fn max_constraint_degree(&self) -> usize;

    fn quotient_chunks(&self) -> usize {
        2 * self.max_constraint_degree().next_power_of_two()
    }

    fn eval<AB>(&self, builder: &mut AB)
    where
        AB: RapFieldBuilder<SC>;
}

#[derive(Debug)]
pub struct RapConstraintFolder<'a, SC: StarkGenericConfig> {
    main: RowWindow<'a, SC::Challenge>,
    aux: RowWindow<'a, SC::Challenge>,
    empty: RowWindow<'a, SC::Challenge>,
    public_values: &'a [Val<SC>],
    context: RapEvalContext<'a, SC::Challenge>,
    is_first_row: SC::Challenge,
    is_last_row: SC::Challenge,
    is_transition: SC::Challenge,
    alpha: SC::Challenge,
    accumulator: SC::Challenge,
}

impl<'a, SC: StarkGenericConfig> RapConstraintFolder<'a, SC> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        main_local: &'a [SC::Challenge],
        main_next: &'a [SC::Challenge],
        aux_local: &'a [SC::Challenge],
        aux_next: &'a [SC::Challenge],
        public_values: &'a [Val<SC>],
        context: RapEvalContext<'a, SC::Challenge>,
        is_first_row: SC::Challenge,
        is_last_row: SC::Challenge,
        is_transition: SC::Challenge,
        alpha: SC::Challenge,
    ) -> Self {
        Self {
            main: RowWindow::from_two_rows(main_local, main_next),
            aux: RowWindow::from_two_rows(aux_local, aux_next),
            empty: RowWindow::from_two_rows(&[], &[]),
            public_values,
            context,
            is_first_row,
            is_last_row,
            is_transition,
            alpha,
            accumulator: SC::Challenge::ZERO,
        }
    }

    pub fn accumulator(&self) -> SC::Challenge {
        self.accumulator
    }
}

impl<'a, SC: StarkGenericConfig> AirBuilder for RapConstraintFolder<'a, SC> {
    type F = Val<SC>;
    type Expr = SC::Challenge;
    type Var = SC::Challenge;
    type PreprocessedWindow = RowWindow<'a, SC::Challenge>;
    type MainWindow = RowWindow<'a, SC::Challenge>;
    type PublicVar = Val<SC>;
    type PeriodicVar = SC::Challenge;

    fn main(&self) -> Self::MainWindow {
        self.main
    }

    fn preprocessed(&self) -> &Self::PreprocessedWindow {
        &self.empty
    }

    fn is_first_row(&self) -> Self::Expr {
        self.is_first_row
    }

    fn is_last_row(&self) -> Self::Expr {
        self.is_last_row
    }

    fn is_transition(&self) -> Self::Expr {
        self.is_transition
    }

    fn assert_zero<I: Into<Self::Expr>>(&mut self, x: I) {
        self.accumulator *= self.alpha;
        self.accumulator += x.into();
    }

    fn public_values(&self) -> &[Self::PublicVar] {
        self.public_values
    }
}

impl<'a, SC: StarkGenericConfig> ExtensionBuilder for RapConstraintFolder<'a, SC> {
    type EF = SC::Challenge;
    type ExprEF = SC::Challenge;
    type VarEF = SC::Challenge;

    fn assert_zero_ext<I>(&mut self, x: I)
    where
        I: Into<Self::ExprEF>,
    {
        self.assert_zero(x.into());
    }
}

impl<'a, SC: StarkGenericConfig> RapAirBuilder for RapConstraintFolder<'a, SC> {
    type AuxWindow = RowWindow<'a, SC::Challenge>;

    fn aux(&self) -> Self::AuxWindow {
        self.aux
    }

    fn rap_context(&self) -> RapEvalContext<'_, Self::EF> {
        self.context
    }
}

pub fn reconstitute_extension_matrix<SC: StarkGenericConfig>(
    flat: RowMajorMatrix<Val<SC>>,
    width: usize,
) -> RowMajorMatrix<SC::Challenge> {
    let values = SC::Challenge::reconstitute_from_base(flat.values);
    RowMajorMatrix::new(values, width)
}

pub fn compose_extension_columns<SC: StarkGenericConfig>(
    coords: &[SC::Challenge],
) -> Vec<SC::Challenge> {
    let dim = SC::Challenge::DIMENSION;
    assert!(
        coords.len().is_multiple_of(dim),
        "flattened extension coordinates must be grouped by the extension degree",
    );

    coords
        .chunks_exact(dim)
        .map(|chunk| {
            chunk
                .iter()
                .enumerate()
                .fold(SC::Challenge::ZERO, |acc, (idx, value)| {
                    acc + *value * SC::Challenge::ith_basis_element(idx).expect("basis element")
                })
        })
        .collect()
}
