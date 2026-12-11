"""stm-tokens-v2 の追加特徴を token から作る。engine の ``token_features`` と同じ値を返す。

利き・当たりは盤上の token だけで決まり、局面全体の特徴のうち入玉宣言に要る点数と
引き分けまでの手数は対局規則と手数から決まる。学習では token の後ろに
``(引き分けまでの手数, 自分の宣言点, 相手の宣言点)`` の 3 列を足した入力を使う。
"""

from __future__ import annotations

from functools import lru_cache

import torch

from .contract import (
    CONTEXT_BLACK_TO_MOVE,
    CONTEXT_POSITION,
    HAND_OFFSETS,
    HAND_TYPE_COUNT,
    OPPONENT_HAND_BASE,
    OPPONENT_HAND_POSITION,
    OWN_HAND_BASE,
    OWN_HAND_POSITION,
    SQUARE_COUNT,
    TOKEN_COUNT,
)

POSITION_FEATURES = 6
SQUARE_FEATURES = 33
SQUARE_BLOCK = SQUARE_COUNT * SQUARE_FEATURES
CONTEXT_COLUMNS = 3

POSITION_CHECK = 0
POSITION_OWN_DECLARATION = 1
POSITION_OPPONENT_DECLARATION = 2
POSITION_OWN_POINTS = 3
POSITION_OPPONENT_POINTS = 4
POSITION_PLIES_TO_DRAW = 5
PLIES_TO_DRAW_MAX = 50

SQUARE_OWN_ATTACKER_TYPES = 0
SQUARE_OPPONENT_ATTACKER_TYPES = 14
SQUARE_OWN_ATTACKS = 28
SQUARE_OPPONENT_ATTACKS = 29
SQUARE_ATTACKED = 30
SQUARE_UNDEFENDED = 31
SQUARE_FORK = 32
ATTACKS_MAX = 5

PIECE_TYPES = 14
_PAWN, _KING = 1, 8
_MAJOR_PIECES = (5, 6, 13, 14)
_HAND_POINTS = (1, 1, 1, 1, 5, 5, 1)

DEFAULT_MAX_GAME_PLY = 512
# (先手の必要点, 後手の必要点, 駒落ちの補正)。駒落ちの規則では、盤上と持駒の合計点 (玉を 1 点) が
# 平手の 56 点に足りない分だけ後手 (上手) の必要点を下げる。
ENTERING_KING_RULES = {
    "NoEnteringKing": (0, 0, False),
    "CSARule24": (31, 31, False),
    "CSARule24H": (31, 31, True),
    "CSARule27": (28, 27, False),
    "CSARule27H": (28, 27, True),
    "TryRule": (0, 0, False),
}
_FULL_SET_POINTS = 56
DEFAULT_ENTERING_KING_RULE = "CSARule27"

_BOARD = 9
_FORWARD = -1
_ORTHOGONAL = ((0, -1), (0, 1), (-1, 0), (1, 0))
_DIAGONAL = ((-1, -1), (1, -1), (-1, 1), (1, 1))
_GOLD = ((-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (0, 1))
_SILVER = ((-1, -1), (0, -1), (1, -1), (-1, 1), (1, 1))
# token の駒 ID 1..14 ごとの (1 歩の向き, 走る向き)。段の負の向きが手番側の前。
_MOVES = {
    1: (((0, -1),), ()),
    2: ((), ((0, -1),)),
    3: (((-1, -2), (1, -2)), ()),
    4: (_SILVER, ()),
    5: ((), _DIAGONAL),
    6: ((), _ORTHOGONAL),
    7: (_GOLD, ()),
    8: (_ORTHOGONAL + _DIAGONAL, ()),
    9: (_GOLD, ()),
    10: (_GOLD, ()),
    11: (_GOLD, ()),
    12: (_GOLD, ()),
    13: (_ORTHOGONAL, _DIAGONAL),
    14: (_DIAGONAL, _ORTHOGONAL),
}


def _inside(file: int, rank: int) -> bool:
    return 0 <= file < _BOARD and 0 <= rank < _BOARD


@lru_cache(maxsize=None)
def tables() -> tuple[torch.Tensor, torch.Tensor]:
    """駒 ID ごとの遮りのない利き ``[29, 81, 81]`` と、2 マスの間のマス ``[81 * 81, 81]``。"""
    reach = torch.zeros((29, SQUARE_COUNT, SQUARE_COUNT), dtype=torch.bool)
    between = torch.zeros((SQUARE_COUNT * SQUARE_COUNT, SQUARE_COUNT))
    for piece, (steps, slides) in _MOVES.items():
        for side, sign in ((0, 1), (14, -1)):
            for source in range(SQUARE_COUNT):
                file, rank = divmod(source, _BOARD)
                for step_file, step_rank in steps:
                    target = (file + step_file, rank + sign * step_rank)
                    if _inside(*target):
                        reach[piece + side, source, target[0] * _BOARD + target[1]] = True
                for step_file, step_rank in slides:
                    target_file, target_rank = file + step_file, rank + sign * step_rank
                    passed: list[int] = []
                    while _inside(target_file, target_rank):
                        target = target_file * _BOARD + target_rank
                        reach[piece + side, source, target] = True
                        between[source * SQUARE_COUNT + target, passed] = 1.0
                        passed.append(target)
                        target_file += step_file
                        target_rank += sign * step_rank
    return reach, between


def attack_matrix(board: torch.Tensor, table: tuple[torch.Tensor, torch.Tensor] | None = None) -> torch.Tensor:
    """``board`` (int64 ``[B, 81]``) の各駒が各マスに利くかを ``[B, 81 起点, 81 利き先]`` で返す。

    ``table`` は :func:`tables` を ``board`` と同じ device に置いたもの。省略すると CPU の表を写す。
    """
    reach, between = table if table is not None else (t.to(board.device) for t in tables())
    occupied = (board != 0).float()
    blocked = (occupied @ between.T).view(-1, SQUARE_COUNT, SQUARE_COUNT) > 0
    return reach[board, torch.arange(SQUARE_COUNT, device=board.device)] & ~blocked


def square_features(tokens: torch.Tensor, attacks: torch.Tensor | None = None) -> torch.Tensor:
    """token ``[B, 96]`` からマスごとの特徴 u8 ``[B, 81, 33]`` を作る。``attacks`` は :func:`attack_matrix` の結果。"""
    board = tokens[:, :SQUARE_COUNT]
    attacks = (attack_matrix(board) if attacks is None else attacks).float()
    own = (board >= 1) & (board <= PIECE_TYPES)
    opponent = board > PIECE_TYPES
    kinds = torch.arange(1, PIECE_TYPES + 1, device=board.device)
    own_types = (board[..., None] == kinds).float()
    opponent_types = (board[..., None] == kinds + PIECE_TYPES).float()
    own_attackers = torch.einsum("bsd,bsk->bdk", attacks, own_types)
    opponent_attackers = torch.einsum("bsd,bsk->bdk", attacks, opponent_types)
    own_count = own_attackers.sum(-1)
    opponent_count = opponent_attackers.sum(-1)
    own_targets = (own & (board != _PAWN)).float()
    opponent_targets = (opponent & (board != _PAWN + PIECE_TYPES)).float()
    fork = (own & (torch.einsum("bsd,bd->bs", attacks, opponent_targets) >= 2)) | (
        opponent & (torch.einsum("bsd,bd->bs", attacks, own_targets) >= 2)
    )
    attacked = (own & (opponent_count > 0)) | (opponent & (own_count > 0))
    undefended = (own & (opponent_count > 0) & (own_count == 0)) | (
        opponent & (own_count > 0) & (opponent_count == 0)
    )
    columns = (
        own_attackers > 0,
        opponent_attackers > 0,
        own_count.clamp(max=ATTACKS_MAX)[..., None],
        opponent_count.clamp(max=ATTACKS_MAX)[..., None],
        attacked[..., None],
        undefended[..., None],
        fork[..., None],
    )
    return torch.cat([column.to(torch.uint8) for column in columns], dim=-1)


def _points(tokens: torch.Tensor, offset: int, hand_position: int, hand_base: int) -> torch.Tensor:
    board = tokens[:, :SQUARE_COUNT] - offset
    on_board = (board >= 1) & (board <= PIECE_TYPES) & (board != _KING)
    major = torch.zeros_like(on_board)
    for piece in _MAJOR_PIECES:
        major |= board == piece
    points = (on_board.long() + 4 * major.long()).sum(-1)
    for kind in range(HAND_TYPE_COUNT):
        count = tokens[:, hand_position + kind] - (hand_base + HAND_OFFSETS[kind])
        points = points + _HAND_POINTS[kind] * count
    return points


def position_features(
    tokens: torch.Tensor, context: torch.Tensor, attacks: torch.Tensor | None = None,
) -> torch.Tensor:
    """token ``[B, 96]`` と ``context`` ``[B, 3]`` から局面全体の特徴 u8 ``[B, 6]`` を作る。"""
    board = tokens[:, :SQUARE_COUNT]
    attacks = attack_matrix(board) if attacks is None else attacks
    opponent = (board > PIECE_TYPES).float()
    attacked_by_opponent = torch.einsum("bsd,bs->bd", attacks.float(), opponent) > 0
    check = (attacked_by_opponent & (board == _KING)).any(-1)
    own_points = _points(tokens, 0, OWN_HAND_POSITION, OWN_HAND_BASE)
    opponent_points = _points(tokens, PIECE_TYPES, OPPONENT_HAND_POSITION, OPPONENT_HAND_BASE)
    columns = (
        check.long(),
        context[:, 1],
        context[:, 2],
        own_points,
        opponent_points,
        context[:, 0],
    )
    return torch.stack(columns, dim=-1).to(torch.uint8)


def context_columns(
    tokens: torch.Tensor,
    plies: torch.Tensor,
    *,
    max_game_ply: int = DEFAULT_MAX_GAME_PLY,
    entering_king_rule: str = DEFAULT_ENTERING_KING_RULE,
) -> torch.Tensor:
    """手数と対局規則から ``(引き分けまでの手数, 自分の宣言点, 相手の宣言点)`` ``[B, 3]`` を作る。

    ``plies`` は局面の手数 (平手の初期局面が 1)。0 は手数の分からない行で、引き分けから遠いとみなす。
    """
    black, white, handicap = ENTERING_KING_RULES[entering_king_rule]
    white = torch.full(tokens.shape[:1], white, dtype=torch.long, device=tokens.device)
    if handicap:
        kings = ((tokens[:, :SQUARE_COUNT] == _KING) | (tokens[:, :SQUARE_COUNT] == _KING + PIECE_TYPES)).sum(-1)
        total = (
            _points(tokens, 0, OWN_HAND_POSITION, OWN_HAND_BASE)
            + _points(tokens, PIECE_TYPES, OPPONENT_HAND_POSITION, OPPONENT_HAND_BASE) + kings
        )
        white = (white - (_FULL_SET_POINTS - total).clamp(min=0)).clamp(min=0)
    remaining = (max_game_ply - plies.long()).clamp(0, PLIES_TO_DRAW_MAX)
    remaining = torch.where(plies.long() > 0, remaining, torch.full_like(remaining, PLIES_TO_DRAW_MAX))
    black_to_move = tokens[:, CONTEXT_POSITION] == CONTEXT_BLACK_TO_MOVE
    own = torch.where(black_to_move, black, white)
    opponent = torch.where(black_to_move, white, black)
    return torch.stack((remaining, own.long(), opponent.long()), dim=-1)


def encode_rows(tokens: torch.Tensor, context: torch.Tensor | None, *, attacks: bool) -> torch.Tensor:
    """engine が ONNX へ渡す u8 の行 ``[token][局面全体][マス]`` を作る。"""
    parts = [tokens[:, :TOKEN_COUNT].to(torch.uint8)]
    matrix = attack_matrix(tokens[:, :SQUARE_COUNT])
    if context is not None:
        parts.append(position_features(tokens[:, :TOKEN_COUNT], context, matrix))
    if attacks:
        parts.append(square_features(tokens[:, :TOKEN_COUNT], matrix).flatten(1))
    return torch.cat(parts, dim=1)
