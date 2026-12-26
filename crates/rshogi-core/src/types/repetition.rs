//! 千日手状態（RepetitionState）

/// 千日手状態
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RepetitionState {
    /// 千日手ではない
    #[default]
    None,
    /// 通常の千日手（引き分け）
    Draw,
    /// 連続王手の千日手で勝ち
    Win,
    /// 連続王手の千日手で負け
    Lose,
    /// 優等局面
    Superior,
    /// 劣等局面
    Inferior,
}

impl RepetitionState {
    /// 千日手かどうか（通常の千日手または連続王手）
    #[inline]
    pub const fn is_repetition(self) -> bool {
        matches!(self, RepetitionState::Draw | RepetitionState::Win | RepetitionState::Lose)
    }

    /// 勝敗が決まる千日手かどうか
    #[inline]
    pub const fn is_decisive(self) -> bool {
        matches!(self, RepetitionState::Win | RepetitionState::Lose)
    }

    /// 優等/劣等局面かどうか
    #[inline]
    pub const fn is_superior_inferior(self) -> bool {
        matches!(self, RepetitionState::Superior | RepetitionState::Inferior)
    }
}
