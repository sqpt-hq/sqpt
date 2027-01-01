//! Deliberate mistakes in the prover. `sqpt-testing` checks that the random tests find each of them.

/// Errors that the fault tests put into the prover. Normally `None`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    /// Treats an equation in the ON of a LEFT JOIN as a dependency in both directions, as for an INNER JOIN
    LeftOnAsInner,
    /// Uses NOT NULL of the right side of a LEFT JOIN as it is
    LeftKeepsNotNull,
    /// Uses the grain of the right side of a LEFT JOIN without considering real rows where it is NULL
    LeftGrainIgnoresNull,
    /// Accepts ON equations that cover only part of the grain of the right side
    LeftPartialGrain,
    /// Assumes that the left columns in the ON equations alone determine the right row
    LeftOnlyEquatedColumns,
    /// Also counts equations between columns of the right side, such as `b.id = b.k`
    LeftRightToRight,
    /// Uses equations inside `or`
    EqualityInsideOr,
    /// Accepts it if any one of the GROUP BY keys is determined
    AnyGroupKey,
    /// Accepts it if any one of the outputs of DISTINCT is determined
    AnyDistinctColumn,
    /// Keeps the lower bound for a sum even if it is negative
    SumKeepsNegativeBound,
    /// Treats aggregates without GROUP BY as NOT NULL
    GlobalAggregateNotNull,
    /// Assumes that count is always at least 1
    CountAtLeastOne,
    /// Treats a case without else as NOT NULL
    CaseIgnoresMissingElse,
    /// Ignores WHERE / HAVING when comparing totals
    SumIgnoresFilter,
    /// Ignores INNER JOIN when comparing totals
    SumIgnoresInnerJoin,
    /// Ignores rows multiplied by a LEFT JOIN when comparing totals
    SumIgnoresFanout,
    /// Ignores DISTINCT when comparing totals
    SumIgnoresDistinct,
    /// Ignores that the product of two decimals may be rounded
    IgnoresRounding,
    /// Treats earlier conditions that are not true as false (forgets NULL)
    NotTrueMeansFalse,
    /// Applies upstream contracts on single rows to the right side of a LEFT JOIN
    LeftKeepsRowContracts,
    /// Checks only the first branch of case and coalesce
    FirstBranchOnly,
    /// Assumes that a branch inside a GROUP BY key is the same for the whole group
    SplitsGroupKeys,
    /// Treats the right side of a LEFT JOIN as always NULL
    LeftIsNull,
    /// Treats a part of `or` in a `check` as true when the other part is false, although it can be NULL
    CheckOrIgnoresNull,
    /// Uses what is known about the current row for the other rows that a function with `over` reads
    OtherRowsAreTheSame,
    /// Assumes that `rows between ...` always includes the current row
    FrameHasCurrentRow,
    /// Assumes that `lag` and `lead` always find a row
    ShiftFindsRow,
    /// Treats `rank()` like `row_number()`
    RankIsUnique,
    /// Assumes that the ON of a LEFT JOIN is true in every row, also in those without a match
    LeftAlwaysMatches,
    /// Assumes that a total is at least the value of each row, even with negative values
    TotalIgnoresSign,
    /// Assumes that `exists`, `in` and their negations keep all rows
    ExistsKeepsRows,
    /// Assumes that the condition in `not exists` is true
    NotExistsMeansMatch,
    /// Assumes that QUALIFY keeps one row of each group, whatever the number
    QualifyKeepsOne,
    /// Uses equations in the ON of a LEFT JOIN to prove `references`
    ReferenceThroughLeftJoin,
    /// Uses the ON of a join to prove that the join finds a match
    ReferenceUsesJoin,
    /// Assumes that a row with NULL in a column with `references` has a match
    ReferenceIgnoresNull,
    /// Assumes that a row has a match although the ON of the join has other conditions
    ReferenceIgnoresConditions,
    /// Assumes that a filtered table still has all values
    ReferenceIgnoresFilter,
    /// Accepts NULL in comparison contracts
    ComparisonIgnoresNull,
    /// Assumes that a `case` that covers all possible values also covers rows with NULL
    CoverageIgnoresNull,
    /// Assumes that the number alone determines the row, ignoring the PARTITION BY keys
    RowNumberIgnoresPartition,
    /// Assumes that the referenced columns alone determine the number (forgets ties)
    RowNumberIgnoresTies,
    /// Assumes that the SELECTs in a union never have rows with the same key
    UnionIgnoresOverlap,
    /// Forgets that both keys can be NULL when comparing the SELECTs in a union
    UnionOverlapIgnoresNull,
    /// Checks only the first SELECT in a union
    UnionFirstOnly,
    /// Assumes that `except` and `intersect` keep all rows of the first SELECT
    ExceptKeepsRows,
    /// Assumes that contracts on any SELECT of an `except` hold for its result
    ExceptUsesOthers,
    /// Forgets that the keys of both tables in a FULL JOIN can be NULL
    FullKeysIgnoreNull,
    /// Assumes that the rows without a match in a FULL JOIN add nothing to a total
    FullTotalIgnoresRest,
    /// Assumes that rows with the same order always come in the same order in `string_agg`
    StringAggIgnoresTies,
    /// Assumes that a text can always be converted
    CastIgnoresFailures,
    /// Assumes that different texts give different numbers (forgets '7' and '007')
    CastKeepsTexts,
    /// Assumes that different texts give different dates, although every text that cannot be converted gives NULL
    CastForgetsFailures,
    /// Assumes that different times give different dates
    CastKeepsTimes,
    /// Assumes that `date_trunc` gives a different value for each date
    TruncKeepsDates,
    /// Assumes that WHERE has already removed rows when it calculates a `cast` in WHERE
    CastAssumesFilter,
    /// Takes the days of every time zone as days in UTC
    DayIgnoresZone,
    /// Assumes that `x <= end` leaves out the end
    PeriodIncludesEnd,
    /// Ignores `interval '1 month'`
    IgnoresMonths,
    /// Takes the start of the month of today as today
    TruncKeepsToday,
    /// Does not notice that a query leaves out rows of `all table where ...`
    AllIgnoresMissing,
    /// Does not notice that a query uses other rows than `all table where ...`
    AllIgnoresExtra,
    /// Takes `x < y` as proven when only `x <= y` is known
    LessMeansAtMost,
    /// Adds up the values of a row although some of them can be NULL, which `sum` leaves out
    SumsForgetNull,
    /// Assumes that `count(distinct x)` is as large as `count(x)`
    DistinctCountsAll,
    /// Assumes that the maximum is below the minimum of a larger value
    MaxBelowMin,
    /// Assumes that `x / y` is at most 1 when `x <= y`, although `y` can be negative
    RatioIgnoresSign,
    /// Assumes that the factors of a product are not negative
    ProductIgnoresSign,
    /// Assumes that `abs` does not change the range
    AbsKeepsRange,
    /// Assumes that `round` cannot reach an excluded bound, or go beyond one between two rounded values
    RoundKeepsBounds,
    /// Assumes that `greatest` and `least` use all arguments, although they leave out NULL
    GreatestCountsNull,
    /// Assumes that a remainder is never negative
    RemainderIsPositive,
    /// Assumes that the first of two subtracted dates is the later one
    DaysArePositive,
    /// Assumes that functions such as `upper` do not change the possible values
    TextsStayTheSame,
    /// Assumes that functions such as `upper` give different results for different values
    FunctionKeepsValues,
    /// Assumes that columns compared with `is not distinct from` are not NULL
    SameMeansSet,
    /// Uses unproven contracts as assumptions in later proofs
    UsesUnproven,
}

impl Fault {
    pub const ALL: &[Fault] = &[
        Fault::LeftOnAsInner,
        Fault::LeftKeepsNotNull,
        Fault::LeftGrainIgnoresNull,
        Fault::LeftPartialGrain,
        Fault::LeftOnlyEquatedColumns,
        Fault::LeftRightToRight,
        Fault::EqualityInsideOr,
        Fault::AnyGroupKey,
        Fault::AnyDistinctColumn,
        Fault::SumKeepsNegativeBound,
        Fault::GlobalAggregateNotNull,
        Fault::CountAtLeastOne,
        Fault::CaseIgnoresMissingElse,
        Fault::SumIgnoresFilter,
        Fault::SumIgnoresInnerJoin,
        Fault::SumIgnoresFanout,
        Fault::SumIgnoresDistinct,
        Fault::IgnoresRounding,
        Fault::NotTrueMeansFalse,
        Fault::LeftKeepsRowContracts,
        Fault::FirstBranchOnly,
        Fault::SplitsGroupKeys,
        Fault::LeftIsNull,
        Fault::CheckOrIgnoresNull,
        Fault::ReferenceIgnoresNull,
        Fault::ReferenceIgnoresConditions,
        Fault::ReferenceIgnoresFilter,
        Fault::ComparisonIgnoresNull,
        Fault::CoverageIgnoresNull,
        Fault::OtherRowsAreTheSame,
        Fault::FrameHasCurrentRow,
        Fault::ShiftFindsRow,
        Fault::RankIsUnique,
        Fault::LeftAlwaysMatches,
        Fault::TotalIgnoresSign,
        Fault::ExistsKeepsRows,
        Fault::NotExistsMeansMatch,
        Fault::QualifyKeepsOne,
        Fault::ReferenceThroughLeftJoin,
        Fault::ReferenceUsesJoin,
        Fault::RowNumberIgnoresPartition,
        Fault::RowNumberIgnoresTies,
        Fault::UnionIgnoresOverlap,
        Fault::UnionOverlapIgnoresNull,
        Fault::UnionFirstOnly,
        Fault::ExceptKeepsRows,
        Fault::ExceptUsesOthers,
        Fault::FullKeysIgnoreNull,
        Fault::FullTotalIgnoresRest,
        Fault::StringAggIgnoresTies,
        Fault::CastIgnoresFailures,
        Fault::CastKeepsTexts,
        Fault::CastForgetsFailures,
        Fault::CastKeepsTimes,
        Fault::TruncKeepsDates,
        Fault::CastAssumesFilter,
        Fault::DayIgnoresZone,
        Fault::PeriodIncludesEnd,
        Fault::IgnoresMonths,
        Fault::TruncKeepsToday,
        Fault::AllIgnoresMissing,
        Fault::AllIgnoresExtra,
        Fault::LessMeansAtMost,
        Fault::SumsForgetNull,
        Fault::DistinctCountsAll,
        Fault::MaxBelowMin,
        Fault::RatioIgnoresSign,
        Fault::ProductIgnoresSign,
        Fault::AbsKeepsRange,
        Fault::RoundKeepsBounds,
        Fault::GreatestCountsNull,
        Fault::RemainderIsPositive,
        Fault::DaysArePositive,
        Fault::TextsStayTheSame,
        Fault::FunctionKeepsValues,
        Fault::SameMeansSet,
        Fault::UsesUnproven,
    ];
}
