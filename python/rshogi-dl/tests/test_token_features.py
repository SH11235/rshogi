"""stm-tokens-v2 の追加特徴が engine と同じ値になることを、engine が書いた固定の行で確かめる。"""

from __future__ import annotations

import json
import random
import unittest
from pathlib import Path

import torch

from rshogi_dl import token_features as features
from rshogi_dl.contract import TOKEN_COUNT

from .support import env_binary
from .test_oracle import load_oracle, run_lines

FIXTURE = Path(__file__).resolve().parents[3] / "crates/rshogi-dl/tests/fixtures/stm-tokens-v2.json"


def _cases() -> list[dict]:
    document = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert document["position_features"] == features.POSITION_FEATURES
    assert document["square_features"] == features.SQUARE_FEATURES
    return document["cases"]


class TokenFeaturesTest(unittest.TestCase):
    def test_python_features_match_engine_rows(self) -> None:
        for case in _cases():
            with self.subTest(sfen=case["sfen"], rule=case["entering_king_rule"]):
                row = torch.tensor(list(bytes.fromhex(case["row"])), dtype=torch.int64)[None]
                tokens = row[:, :TOKEN_COUNT]
                ply = torch.tensor([int(case["sfen"].split()[-1])])
                context = features.context_columns(
                    tokens, ply, max_game_ply=case["max_game_ply"],
                    entering_king_rule=case["entering_king_rule"],
                )
                encoded = features.encode_rows(tokens, context, attacks=True)
                self.assertEqual(encoded.dtype, torch.uint8)
                expected = row.to(torch.uint8)
                position_end = TOKEN_COUNT + features.POSITION_FEATURES
                self.assertEqual(encoded[0, TOKEN_COUNT:position_end].tolist(),
                                 expected[0, TOKEN_COUNT:position_end].tolist())
                squares = encoded[0, position_end:].view(-1, features.SQUARE_FEATURES)
                expected_squares = expected[0, position_end:].view(-1, features.SQUARE_FEATURES)
                for square in range(squares.shape[0]):
                    self.assertEqual(squares[square].tolist(), expected_squares[square].tolist(), square)

    def test_batched_rows_match_single_rows_and_layouts(self) -> None:
        rows = torch.stack([torch.tensor(list(bytes.fromhex(case["row"])), dtype=torch.int64)
                            for case in _cases()])
        tokens = rows[:, :TOKEN_COUNT]
        context = rows[:, TOKEN_COUNT:TOKEN_COUNT + features.POSITION_FEATURES][:, [5, 1, 2]]
        self.assertTrue(torch.equal(features.encode_rows(tokens, context, attacks=True), rows.to(torch.uint8)))
        attacks_only = features.encode_rows(tokens, None, attacks=True)
        self.assertEqual(attacks_only.shape[1], TOKEN_COUNT + features.SQUARE_BLOCK)
        position_only = features.encode_rows(tokens, context, attacks=False)
        self.assertEqual(position_only.shape[1], TOKEN_COUNT + features.POSITION_FEATURES)

    def test_unknown_plies_are_far_from_the_draw(self) -> None:
        tokens = torch.zeros((3, TOKEN_COUNT), dtype=torch.int64)
        tokens[:, -1] = torch.tensor([119, 120, 119])
        context = features.context_columns(tokens, torch.tensor([0, 512, 470]), max_game_ply=512)
        self.assertEqual(context.tolist(), [[50, 28, 27], [0, 27, 28], [42, 28, 27]])


def _random_playouts(seed: int, count: int) -> list[str]:
    import cshogi

    rng = random.Random(seed)
    sfens = []
    while len(sfens) < count:
        board = cshogi.Board()
        for _ in range(rng.randrange(1, 160)):
            moves = list(board.legal_moves)
            if not moves or board.is_draw() or board.is_nyugyoku():
                break
            board.push(rng.choice(moves))
        sfens.append(board.sfen())
    return sfens


class EngineTokenFeaturesTest(unittest.TestCase):
    def test_engine_rows_match_on_random_playouts(self) -> None:
        binary = env_binary(self, "RSHOGI_ENCODE_BIN")
        load_oracle(self)
        sfens = _random_playouts(7, 400)
        lines = run_lines(binary, ["--stm-tokens-v2"], sfens).splitlines()
        self.assertEqual(len(lines), len(sfens))
        rows = torch.tensor([json.loads(line)["row"] for line in lines], dtype=torch.int64)
        plies = torch.tensor([int(sfen.split()[-1]) for sfen in sfens])
        tokens = rows[:, :TOKEN_COUNT]
        context = features.context_columns(tokens, plies)
        encoded = features.encode_rows(tokens, context, attacks=True)
        mismatched = (encoded != rows.to(torch.uint8)).any(1).nonzero().flatten().tolist()
        self.assertEqual([sfens[index] for index in mismatched], [])
        squares = rows[:, TOKEN_COUNT + features.POSITION_FEATURES:].view(len(sfens), -1, features.SQUARE_FEATURES)
        # 利きの数の上限・両取り・当たりの各境界が標本に含まれることを確かめる。
        for column in (features.SQUARE_OWN_ATTACKS, features.SQUARE_OPPONENT_ATTACKS):
            self.assertTrue((squares[..., column] == features.ATTACKS_MAX).any())
        for column in (features.SQUARE_FORK, features.SQUARE_UNDEFENDED):
            self.assertTrue((squares[..., column] == 1).any())


if __name__ == "__main__":
    unittest.main()
