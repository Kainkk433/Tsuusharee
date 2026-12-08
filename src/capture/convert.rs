//! Conversão BGRA -> I420 (BT.601 limitado) com redimensionamento opcional, paralelizada com rayon.

use rayon::prelude::*;

#[inline(always)]
fn y_of(b: i32, g: i32, r: i32) -> u8 {
    (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8
}
#[inline(always)]
fn u_of(b: i32, g: i32, r: i32) -> u8 {
    (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8
}
#[inline(always)]
fn v_of(b: i32, g: i32, r: i32) -> u8 {
    (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8
}

/// Calcula as dimensões de saída (pares) respeitando uma altura máxima (0 = nativo).
pub fn target_dims(w: u32, h: u32, max_h: u32) -> (usize, usize) {
    let (mut dw, mut dh) = (w as usize, h as usize);
    if max_h > 0 && h > max_h {
        dh = max_h as usize;
        dw = (w as usize * dh) / h as usize;
    }
    // limite do H.264 baseline do openh264 e evitar dimensões ímpares
    if dw > 3840 {
        dh = dh * 3840 / dw;
        dw = 3840;
    }
    ((dw & !1).max(2), (dh & !1).max(2))
}

/// `src` é BGRA sem padding (stride = sw*4). Escreve I420 em `out` (redimensiona se preciso).
pub fn bgra_to_i420(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize, out: &mut Vec<u8>) {
    let y_size = dw * dh;
    let cw = dw / 2;
    let ch = dh / 2;
    out.resize(y_size + 2 * cw * ch, 0);
    let stride = sw * 4;
    let (y_plane, uv) = out.split_at_mut(y_size);
    let (u_plane, v_plane) = uv.split_at_mut(cw * ch);

    let same = sw == dw && sh == dh;
    // mapeamento dst -> src (pré-calculado)
    let xs: Vec<usize> = (0..dw)
        .map(|x| if same { x } else { x * sw / dw })
        .collect();
    let ys: Vec<usize> = (0..dh)
        .map(|y| if same { y } else { y * sh / dh })
        .collect();
    let sx_max = sw - 1;
    let sy_max = sh - 1;

    #[inline(always)]
    fn px(src: &[u8], stride: usize, x: usize, y: usize) -> (i32, i32, i32) {
        let i = y * stride + x * 4;
        (src[i] as i32, src[i + 1] as i32, src[i + 2] as i32)
    }

    // Plano Y
    y_plane.par_chunks_mut(dw).enumerate().for_each(|(y, row)| {
        let sy = ys[y];
        if same {
            let srow = &src[sy * stride..sy * stride + sw * 4];
            for (x, o) in row.iter_mut().enumerate() {
                let p = &srow[x * 4..x * 4 + 4];
                *o = y_of(p[0] as i32, p[1] as i32, p[2] as i32);
            }
        } else {
            let sy1 = (sy + 1).min(sy_max);
            for (x, o) in row.iter_mut().enumerate() {
                let sx = xs[x];
                let sx1 = (sx + 1).min(sx_max);
                let (b0, g0, r0) = px(src, stride, sx, sy);
                let (b1, g1, r1) = px(src, stride, sx1, sy);
                let (b2, g2, r2) = px(src, stride, sx, sy1);
                let (b3, g3, r3) = px(src, stride, sx1, sy1);
                *o = y_of(
                    (b0 + b1 + b2 + b3) >> 2,
                    (g0 + g1 + g2 + g3) >> 2,
                    (r0 + r1 + r2 + r3) >> 2,
                );
            }
        }
    });

    // Planos U e V (média 2x2)
    u_plane
        .par_chunks_mut(cw)
        .zip(v_plane.par_chunks_mut(cw))
        .enumerate()
        .for_each(|(cy, (urow, vrow))| {
            let sy0 = ys[cy * 2];
            let sy1 = ys[(cy * 2 + 1).min(dh - 1)];
            for cx in 0..cw {
                let sx0 = xs[cx * 2];
                let sx1 = xs[(cx * 2 + 1).min(dw - 1)];
                let (b0, g0, r0) = px(src, stride, sx0, sy0);
                let (b1, g1, r1) = px(src, stride, sx1, sy0);
                let (b2, g2, r2) = px(src, stride, sx0, sy1);
                let (b3, g3, r3) = px(src, stride, sx1, sy1);
                let b = (b0 + b1 + b2 + b3) >> 2;
                let g = (g0 + g1 + g2 + g3) >> 2;
                let r = (r0 + r1 + r2 + r3) >> 2;
                urow[cx] = u_of(b, g, r);
                vrow[cx] = v_of(b, g, r);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dims_are_even_and_scaled() {
        assert_eq!(target_dims(2560, 1440, 1080), (1920, 1080));
        assert_eq!(target_dims(1921, 1081, 0), (1920, 1080));
        assert_eq!(target_dims(1280, 720, 1080), (1280, 720));
    }

    #[test]
    fn white_and_black() {
        let src = vec![255u8; 4 * 4 * 4];
        let mut out = Vec::new();
        bgra_to_i420(&src, 4, 4, 4, 4, &mut out);
        assert_eq!(out[0], 235);
        assert_eq!(out[16], 128);
        let src = vec![0u8; 8 * 8 * 4];
        bgra_to_i420(&src, 8, 8, 4, 4, &mut out);
        assert_eq!(out[0], 16);
        assert_eq!(out.len(), 4 * 4 * 3 / 2);
    }
}
