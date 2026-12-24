//! Apple CommonCrypto AES bridge. Does not expose or log guest keys/data.
use aes::{
    cipher::{consts::U16, Block, BlockDecrypt, BlockEncrypt, BlockSizeUser, KeyInit},
    Aes128, Aes192, Aes256,
};
use wineglass_runtime::{
    stubs::{stub_handler, StubArgs, StubOutcome, StubRegistry},
    GuestMemory,
};
const PARAM: i32 = -4300;
const BUFFER: i32 = -4301;
const ALIGN: i32 = -4303;
const DECODE: i32 = -4304;
const UNSUPPORTED: i32 = -4305;
const MAX_INPUT: usize = 16 * 1024 * 1024;
fn aes_mode<C: BlockEncrypt + BlockDecrypt + KeyInit + BlockSizeUser<BlockSize = U16>>(
    key: &[u8],
    iv: [u8; 16],
    input: &[u8],
    encrypt: bool,
    ecb: bool,
    padding: bool,
) -> Result<Vec<u8>, i32> {
    let cipher = C::new_from_slice(key).map_err(|_| PARAM)?;
    let mut out = input.to_vec();
    let mut chain = iv;
    if encrypt && padding {
        let pad = 16 - out.len() % 16;
        out.resize(out.len() + pad, pad as u8);
    }
    if out.len() % 16 != 0 || (!encrypt && padding && out.is_empty()) {
        return Err(ALIGN);
    }
    for chunk in out.chunks_exact_mut(16) {
        let mut block = Block::<C>::clone_from_slice(chunk);
        if encrypt {
            if !ecb {
                for (v, c) in block.iter_mut().zip(chain) {
                    *v ^= c;
                }
            }
            cipher.encrypt_block(&mut block);
            if !ecb {
                chain.copy_from_slice(&block);
            }
        } else {
            let mut next = [0u8; 16];
            next.copy_from_slice(chunk);
            cipher.decrypt_block(&mut block);
            if !ecb {
                for (v, c) in block.iter_mut().zip(chain) {
                    *v ^= c;
                }
                chain = next;
            }
        }
        chunk.copy_from_slice(&block);
    }
    if !encrypt && padding {
        let pad = *out.last().ok_or(DECODE)? as usize;
        if !(1..=16).contains(&pad)
            || pad > out.len()
            || !out[out.len() - pad..].iter().all(|v| *v == pad as u8)
        {
            return Err(DECODE);
        }
        out.truncate(out.len() - pad);
    }
    Ok(out)
}
fn crypt(a: &StubArgs, m: &mut GuestMemory) -> Result<(), i32> {
    let [op, alg, options, key, key_len, iv, data, n] = a.args;
    if alg != 0 {
        return Err(UNSUPPORTED);
    }
    if op > 1
        || options & !3 != 0
        || !matches!(key_len, 16 | 24 | 32)
        || key == 0
        || n > MAX_INPUT as u64
    {
        return Err(PARAM);
    }
    let out = m.read_u64(a.sp).map_err(|_| PARAM)?;
    let cap = m
        .read_u64(a.sp.checked_add(8).ok_or(PARAM)?)
        .map_err(|_| PARAM)?;
    let moved = m
        .read_u64(a.sp.checked_add(16).ok_or(PARAM)?)
        .map_err(|_| PARAM)?;
    if moved == 0 || !m.is_mapped(moved, 8) {
        return Err(PARAM);
    }
    let key = m.read_bytes(key, key_len as usize).map_err(|_| PARAM)?;
    let mut iv_bytes = [0u8; 16];
    if options & 2 == 0 && iv != 0 {
        iv_bytes.copy_from_slice(&m.read_bytes(iv, 16).map_err(|_| PARAM)?);
    }
    let input = if n == 0 {
        Vec::new()
    } else {
        if data == 0 {
            return Err(PARAM);
        }
        m.read_bytes(data, n as usize).map_err(|_| PARAM)?
    };
    let result = match key_len {
        16 => aes_mode::<Aes128>(
            &key,
            iv_bytes,
            &input,
            op == 0,
            options & 2 != 0,
            options & 1 != 0,
        ),
        24 => aes_mode::<Aes192>(
            &key,
            iv_bytes,
            &input,
            op == 0,
            options & 2 != 0,
            options & 1 != 0,
        ),
        32 => aes_mode::<Aes256>(
            &key,
            iv_bytes,
            &input,
            op == 0,
            options & 2 != 0,
            options & 1 != 0,
        ),
        _ => Err(PARAM),
    }?;
    if result.len() as u64 > cap {
        return Err(BUFFER);
    }
    if !result.is_empty() && (out == 0 || !m.is_mapped(out, result.len() as u64)) {
        return Err(PARAM);
    }
    if !result.is_empty() {
        m.write_bytes(out, &result).map_err(|_| PARAM)?;
    }
    m.write_u64(moved, result.len() as u64).map_err(|_| PARAM)?;
    Ok(())
}
pub(super) fn install(reg: &mut StubRegistry) {
    reg.register(
        "CCCrypt",
        stub_handler(|a, m, _| {
            let status = crypt(a, m).err().unwrap_or(0);
            if std::env::var_os("WINEGLASS_CRYPTO_TRACE").is_some() {
                eprintln!(
                    "[commoncrypto] CCCrypt op={} input_len={} status={status}",
                    a.args[0], a.args[7]
                );
            }
            StubOutcome::Return(status as u32 as u64)
        }),
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nist_cbc_known_answer_and_padding() {
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let plain = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let expected = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];
        assert_eq!(
            aes_mode::<Aes128>(&key, iv, &plain, true, false, false).unwrap(),
            expected
        );
        assert_eq!(
            aes_mode::<Aes128>(&key, iv, &expected, false, false, false).unwrap(),
            plain
        );
        let encrypted = aes_mode::<Aes256>(&[0; 32], iv, b"guest test", true, false, true).unwrap();
        assert_eq!(
            aes_mode::<Aes256>(&[0; 32], iv, &encrypted, false, false, true).unwrap(),
            b"guest test"
        );
        assert_eq!(
            aes_mode::<Aes128>(&key, iv, &plain[..3], true, false, false),
            Err(ALIGN)
        );
    }
}
