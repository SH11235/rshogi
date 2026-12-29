"""Fused FFN residual and LayerNorm for CUDA training."""

import torch
import triton
import triton.language as tl

from ._residual_norm import RESIDUAL_NORM_WIDTHS, _add_normalize


@triton.jit
def _shuffle_xor(value, offset: tl.constexpr):
    return tl.inline_asm_elementwise(
        "shfl.sync.bfly.b32 $0, $1, $2, 31, -1;",
        constraints="=f,f,r", args=[value, offset], dtype=tl.float32, is_pure=True, pack=1,
    )


@triton.jit
def _lane_zero(value):
    return tl.inline_asm_elementwise(
        "shfl.sync.idx.b32 $0, $1, 0, 31, -1;",
        constraints="=f,f", args=[value], dtype=tl.float32, is_pure=True, pack=1,
    )


@triton.jit
def _combine_stats(mean, squares, count, peer_mean, peer_squares, peer_count):
    total = count + peer_count
    reciprocal = tl.div_rn(1.0, tl.maximum(total, 1.0))
    fraction = count * reciprocal
    peer_fraction = peer_count * reciprocal
    delta = mean - peer_mean
    mean = tl.fma(peer_fraction, peer_mean, fraction * mean)
    squares = tl.fma((delta * delta) * peer_count, fraction, squares + peer_squares)
    return mean, squares, total


@triton.jit
def _warp_stats(residual, update, added, start, valid, full: tl.constexpr):
    values = ()
    mean = tl.full((32,), 0.0, tl.float32)
    squares = tl.full((32,), 0.0, tl.float32)
    if not full:
        count = tl.where(valid, 4.0, 0.0)
    for i in tl.static_range(4):
        value = tl.load(residual + start + i, valid, 0) + tl.load(update + start + i, valid, 0).to(tl.float32)
        values += (value,)
        tl.store(added + start + i, value, valid)
        delta = value - mean
        mean = tl.fma(delta, 1.0 / (i + 1), mean)
        squares = tl.fma(delta, value - mean, squares)
    # Keeping the native Welford reduction order preserves BF16 rounding at midpoints.
    for stage in tl.static_range(5):
        peer_mean = _shuffle_xor(mean, 16 >> stage)
        peer_squares = _shuffle_xor(squares, 16 >> stage)
        if full:
            delta = mean - peer_mean
            mean = mean * 0.5 + peer_mean * 0.5
            squares = tl.fma(delta * delta, 2.0 * (1 << stage), squares + peer_squares)
        else:
            peer_count = _shuffle_xor(count, 16 >> stage)
            mean, squares, count = _combine_stats(mean, squares, count, peer_mean, peer_squares, peer_count)
    return values, mean, squares


@triton.jit
def _forward(
    residual, update, weight, bias, added, normalized, means, inverse_devs, eps: tl.constexpr, width: tl.constexpr,
):
    lane = tl.arange(0, 32)
    row = tl.program_id(0)
    col = 4 * lane
    start = width * row + col
    values, mean, squares = _warp_stats(residual, update, added, start, True, True)
    if width > 128:
        valid = col + 128 < width
        right, right_mean, right_squares = _warp_stats(residual, update, added, start + 128, valid, width == 256)
        if width == 256:
            delta = mean - right_mean
            mean = mean * 0.5 + right_mean * 0.5
            squares = tl.fma(delta * delta, 64.0, squares + right_squares)
        else:
            mean, squares, _ = _combine_stats(
                _lane_zero(mean), _lane_zero(squares), 128.0,
                _lane_zero(right_mean), _lane_zero(right_squares), width - 128.0,
            )
    if width == 128 or width == 256:
        variance = squares * (1.0 / width)
    else:
        variance = tl.div_rn(squares, width * 1.0)
    inverse = tl.rsqrt(variance + eps)
    tl.store(means + row + lane, mean, lane == 0)
    tl.store(inverse_devs + row + lane, inverse, lane == 0)
    for i in tl.static_range(4):
        scale = tl.load(weight + col + i)
        shift = tl.load(bias + col + i)
        output = tl.fma(scale, inverse * (values[i] - mean), shift)
        tl.store(normalized + start + i, output)
        if width > 128:
            scale_right = tl.load(weight + col + 128 + i, valid, 0)
            shift_right = tl.load(bias + col + 128 + i, valid, 0)
            right_output = tl.fma(scale_right, inverse * (right[i] - mean), shift_right)
            tl.store(normalized + start + 128 + i, right_output, valid)


@triton.jit
def _wide_forward(
    residual, update, weight, bias, added, normalized, means, inverse_devs, eps: tl.constexpr, width: tl.constexpr,
):
    lane = tl.arange(0, 32)
    row = tl.program_id(0)
    col = 4 * lane
    start = width * row + col
    chunks: tl.constexpr = (width + 127) // 128
    values = ()
    for i in tl.static_range(chunks):
        if 128 * (i + 1) <= width:
            block, block_mean, block_squares = _warp_stats(residual, update, added, start + 128 * i, True, True)
        else:
            block, block_mean, block_squares = _warp_stats(
                residual, update, added, start + 128 * i, col + 128 * i < width, False,
            )
        values += block
        block_mean = _lane_zero(block_mean)
        block_squares = _lane_zero(block_squares)
        if i == 0:
            mean, squares = block_mean, block_squares
        else:
            mean, squares, _ = _combine_stats(
                mean, squares, 128.0 * i, block_mean, block_squares, min(128, width - 128 * i) * 1.0,
            )
    variance = tl.div_rn(squares, width * 1.0)
    inverse = tl.rsqrt(variance + eps)
    tl.store(means + row + lane, mean, lane == 0)
    tl.store(inverse_devs + row + lane, inverse, lane == 0)
    for i in tl.static_range(chunks):
        valid = col + 128 * i < width
        for j in tl.static_range(4):
            offset = 128 * i + j
            scale = tl.load(weight + col + offset, valid, 0)
            shift = tl.load(bias + col + offset, valid, 0)
            output = tl.fma(scale, inverse * (values[4 * i + j] - mean), shift)
            tl.store(normalized + start + offset, output, valid)


@triton.jit
def _input_gradient(
    data, means, inverse_devs, scale, residual_upstream, norm_upstream, residual_grad, update_grad, width: tl.constexpr,
    block_width: tl.constexpr, has_residual_upstream: tl.constexpr = True,
):
    row = tl.program_id(0)
    col = tl.arange(0, block_width)
    offsets = row * width + col
    valid = col < width
    average = tl.load(means + row)
    inverse = tl.load(inverse_devs + row)
    normalized = (tl.load(data + offsets, valid, 0) - average) * inverse
    weighted = tl.load(norm_upstream + offsets, valid, 0).to(tl.float32) * tl.load(scale + col, valid, 0)
    center = tl.sum(weighted) / width
    stretch = tl.sum(weighted * normalized) / width
    gradient = ((weighted - center) - normalized * stretch) * inverse
    if has_residual_upstream:
        gradient += tl.load(residual_upstream + offsets, valid, 0)
    tl.store(residual_grad + offsets, gradient, valid)
    tl.store(update_grad + offsets, gradient, valid)


@triton.jit
def _affine_partial(data, means, inverse_devs, norm_upstream, out, rows: tl.constexpr, width: tl.constexpr):
    row_block = tl.program_id(0)
    cols = tl.program_id(1) * 32 + tl.arange(0, 32)
    positions = row_block * 64 + tl.arange(0, 64)
    offsets = positions[:, None] * width + cols[None, :]
    valid = positions < rows
    upstream = tl.load(norm_upstream + offsets, valid[:, None], 0).to(tl.float32)
    x = tl.load(data + offsets, valid[:, None], 0)
    avg = tl.load(means + positions, valid, 0)
    inverse = tl.load(inverse_devs + positions, valid, 0)
    scale_grad = tl.sum(((x - avg[:, None]) * inverse[:, None]) * upstream, 0)
    shift_grad = tl.sum(upstream, 0)
    tl.store(out + row_block * 2 * width + cols, scale_grad)
    tl.store(out + row_block * 2 * width + width + cols, shift_grad)


@triton.jit
def _input_and_affine_grad(
    data, means, inverse_devs, scale, residual_upstream, norm_upstream, residual_grad, update_grad,
    affine, rows: tl.constexpr, width: tl.constexpr, block_width: tl.constexpr, tile_rows: tl.constexpr,
    has_residual_upstream: tl.constexpr = True,
):
    tile = tl.program_id(0)
    row = tile * tile_rows + tl.arange(0, tile_rows)
    col = tl.arange(0, block_width)
    valid_row = row < rows
    valid_col = col < width
    valid = valid_row[:, None] & valid_col[None, :]
    offsets = row[:, None] * width + col[None, :]
    x = tl.load(data + offsets, valid, 0)
    upstream = tl.load(norm_upstream + offsets, valid, 0).to(tl.float32)
    average = tl.load(means + row, valid_row, 0)
    inverse = tl.load(inverse_devs + row, valid_row, 0)
    normalized = (x - average[:, None]) * inverse[:, None]
    weighted = upstream * tl.load(scale + col, valid_col, 0)[None, :]
    center = tl.sum(weighted, 1) / width
    stretch = tl.sum(weighted * normalized, 1) / width
    gradient = ((weighted - center[:, None]) - normalized * stretch[:, None]) * inverse[:, None]
    if has_residual_upstream:
        gradient += tl.load(residual_upstream + offsets, valid, 0)
    tl.store(residual_grad + offsets, gradient, valid)
    tl.store(update_grad + offsets, gradient, valid)
    affine_offsets = tile * 2 * width + col
    tl.store(affine + affine_offsets, tl.sum(normalized * upstream, 0), valid_col)
    tl.store(affine + affine_offsets + width, tl.sum(upstream, 0), valid_col)


class _ResidualNorm(torch.autograd.Function):
    @staticmethod
    def forward(ctx, residual, update, weight, bias, eps, fuse_backward, return_residual, fp32_output):
        added = torch.empty_like(residual)
        normalized = torch.empty_like(residual if fp32_output else update)
        means = torch.empty(residual.shape[:-1], device=residual.device, dtype=torch.float32)
        inverse = torch.empty_like(means)
        width = weight.numel()
        forward = _wide_forward if width > 256 else _forward
        forward[(means.numel(),)](
            residual, update, weight, bias, added, normalized, means, inverse, eps, width,
            num_warps=1, enable_fp_fusion=width in (128, 256),
        )
        ctx.save_for_backward(added, means, inverse, weight)
        ctx.fuse_backward = fuse_backward
        ctx.return_residual = return_residual
        return (added, normalized) if return_residual else normalized

    @staticmethod
    def backward(ctx, *upstream):
        data, means, inverse, weight = ctx.saved_tensors
        if ctx.return_residual:
            residual_upstream, norm_upstream = upstream
            residual_upstream = residual_upstream.contiguous()
        else:
            residual_upstream = data
            norm_upstream, = upstream
        norm_upstream = norm_upstream.contiguous()
        residual_grad = torch.empty_like(data)
        update_grad = torch.empty_like(data, dtype=torch.bfloat16)
        rows = means.numel()
        width = weight.numel()
        block_width = triton.next_power_of_2(width)
        if not ctx.fuse_backward:
            _input_gradient[(rows,)](
                data, means, inverse, weight, residual_upstream, norm_upstream, residual_grad, update_grad,
                width, block_width, ctx.return_residual, num_warps=4,
            )
        tile_rows = (8 if width > 256 else 16) if ctx.fuse_backward else 64
        tiles = triton.cdiv(rows, tile_rows)
        partial = torch.empty((tiles, 2 * width), dtype=torch.float32, device=data.device)
        if ctx.fuse_backward:
            _input_and_affine_grad[(tiles,)](
                data, means, inverse, weight, residual_upstream, norm_upstream, residual_grad, update_grad,
                partial, rows, width, block_width, tile_rows, ctx.return_residual,
                num_warps=4 if width == 128 else 8,
            )
        else:
            _affine_partial[(tiles, width // 32)](data, means, inverse, norm_upstream, partial, rows, width, num_warps=4)
        scale, shift = partial.sum(0).chunk(2)
        return residual_grad, update_grad, scale, shift, None, None, None, None


def ffn_residual_norm(residual, update, weight, bias, eps, *, fuse_backward=False, return_residual=True,
                      fp32_output=False):
    width = residual.shape[-1] if residual.ndim else 0
    if (
        not residual.is_cuda
        or width not in RESIDUAL_NORM_WIDTHS
        or not residual.numel()
        or update.shape != residual.shape
        or weight.shape != (width,)
        or bias.shape != (width,)
        or residual.dtype != torch.float32
        or update.dtype != torch.bfloat16
        or weight.dtype != torch.float32
        or bias.dtype != torch.float32
        or any(t.device != residual.device for t in (update, weight, bias))
        or not all(t.is_contiguous() for t in (residual, update, weight, bias))
    ):
        added, normalized = _add_normalize(residual, update, weight, bias, eps)
        return (added, normalized) if return_residual else normalized
    return _ResidualNorm.apply(residual, update, weight, bias, eps, fuse_backward, return_residual, fp32_output)
