use crate::fs::ext2::{self, LOCK_PASSWORD};
use super::Account;
use alloc::vec::Vec;
use argon2::{Algorithm, Argon2, Block, Params, Version};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

// Fixed v1 policy. Reject unsupported on-disk costs before allocating.
const M_COST: u32 = 19 * 1024;
const T_COST: u32 = 2;
const P_COST: u32 = 1;
const MAGIC: &[u8; 8] = b"LeafA2id";
const FIELDS: [u32; 5] = [1, Version::V0x13 as u32, M_COST, T_COST, P_COST];
const SIZE: usize = 8 + 4 * FIELDS.len() + 16 + 32;
type Error = &'static [u8];
const READ_ERROR: Error = b"Cannot read password";
const HASH_ERROR: Error = b"Cannot hash password";
pub(super) const MISMATCH: Error = b"Incorrect password";

pub(super) struct Password {
    salt: [u8; 16],
    tag: Zeroizing<[u8; 32]>,
}

impl Password {
    fn derive(input: &[u8], salt: [u8; 16]) -> Result<Self, Error> {
        let params = Params::new(M_COST, T_COST, P_COST, Some(32)).map_err(|_| HASH_ERROR)?;
        let engine = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(M_COST as usize)
            .map_err(|_| HASH_ERROR)?;
        blocks.resize(M_COST as usize, Block::default());
        let mut tag = Zeroizing::new([0; 32]);
        let result = engine.hash_password_into_with_memory(input, &salt, &mut *tag, &mut blocks);
        for block in &mut blocks {
            block.zeroize();
        }
        result.map_err(|_| HASH_ERROR)?;
        Ok(Self { salt, tag })
    }

    pub(super) fn verify(&self, input: &[u8]) -> Result<(), Error> {
        let candidate = Self::derive(input, self.salt)?;
        if self.tag.ct_eq(&*candidate.tag).into() {
            Ok(())
        } else {
            Err(MISMATCH)
        }
    }

    pub(super) fn create(input: &[u8]) -> Result<Self, Error> {
        if input.is_empty() {
            return Err(b"Enter a password");
        }
        let mut salt = [0; 16];
        // Never use the clock-based fallback in the general random syscall.
        for word in salt.chunks_exact_mut(8) {
            let random = crate::arch::syscall::hardware_random_u64()
                .ok_or(b"Hardware RNG unavailable".as_slice())?;
            word.copy_from_slice(&random.to_le_bytes());
        }
        Self::derive(input, salt)
    }

    fn encode(&self) -> Zeroizing<[u8; SIZE]> {
        let mut record = Zeroizing::new([0; SIZE]);
        record[..8].copy_from_slice(MAGIC);
        for (dst, field) in record[8..28].chunks_exact_mut(4).zip(FIELDS) {
            dst.copy_from_slice(&field.to_le_bytes());
        }
        record[28..44].copy_from_slice(&self.salt);
        record[44..].copy_from_slice(&*self.tag);
        record
    }

    fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let payload = if bytes.len() == SIZE && bytes.starts_with(MAGIC) {
            for (src, field) in bytes[8..28].chunks_exact(4).zip(FIELDS) {
                if src != field.to_le_bytes() {
                    return Err(READ_ERROR);
                }
            }
            &bytes[28..]
        } else if bytes.len() == 56 && bytes.starts_with(b"LeafA2i1") {
            // Previous binary records used the same fixed costs. Upgrade after verification.
            &bytes[8..]
        } else {
            return Err(READ_ERROR);
        };
        let mut tag = Zeroizing::new([0; 32]);
        tag.copy_from_slice(&payload[16..]);
        Ok(Self {
            salt: payload[..16].try_into().unwrap(),
            tag,
        })
    }

    pub(super) fn load() -> Result<(Account, Option<Self>), Error> {
        if ext2::inode_mode(LOCK_PASSWORD)
            .map_err(|_| READ_ERROR)?
            .is_none()
        {
            return Ok((Account::Unconfigured, None));
        }
        let mut record = Zeroizing::new([0; SIZE]);
        let (len, total) = ext2::read_file(LOCK_PASSWORD, &mut *record)
            .map_err(|_| READ_ERROR)?
            .ok_or(READ_ERROR)?;
        if total != len as u64 {
            return Err(READ_ERROR);
        }
        if &record[..len] == b"LeafOff1" {
            return Ok((Account::Disabled, None));
        }
        Ok((Account::Protected, Some(Self::decode(&record[..len])?)))
    }

    pub(super) fn disable() -> Result<(), Error> {
        ext2::write_config(LOCK_PASSWORD, b"LeafOff1")
            .and_then(|_| ext2::sync())
            .map_err(|_| b"Cannot remove password".as_slice())
    }

    pub(super) fn persist(&self) -> Result<(), Error> {
        ext2::write_config(LOCK_PASSWORD, &*self.encode())
            .and_then(|_| ext2::sync())
            .map_err(|_| b"Cannot save password".as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_case]
    fn salted_record_round_trip() {
        let mut record = Password::derive(b"leaf", [1; 16]).unwrap().encode();
        let other = Password::derive(b"leaf", [2; 16]).unwrap().encode();
        assert_ne!(record[44..], other[44..]);
        let loaded = Password::decode(&*record).unwrap();
        assert!(loaded.verify(b"wrong").is_err());
        assert!(loaded.verify(b"leaf").is_ok());
        assert!(Password::decode(&record[..SIZE - 1]).is_err());
        assert!(Password::decode(b"leaf").is_err());
        for i in [8, 12, 16, 20, 24] {
            record[i] ^= 1;
            assert!(Password::decode(&*record).is_err());
            record[i] ^= 1;
        }
        let mut old = [0; 56];
        old[..8].copy_from_slice(b"LeafA2i1");
        old[8..].copy_from_slice(&record[28..]);
        assert!(Password::decode(&old).unwrap().verify(b"leaf").is_ok());
    }
}
