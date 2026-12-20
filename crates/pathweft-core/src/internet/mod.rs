//! Offline E-82 codecs. Authentication here does not grant contact or relay access.
pub mod carrier;
pub mod keys;
pub mod nip44;
pub mod nip59;
pub mod records;

#[derive(Debug, thiserror::Error)]
#[error("invalid internet transport data or cryptographic failure")]
pub struct Invalid;
impl From<crate::Error> for Invalid {
    fn from(_: crate::Error) -> Self {
        Self
    }
}
type Result<T> = std::result::Result<T, Invalid>;
fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Invalid)
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (v, rest) = self.0.split_at_checked(n).ok_or(Invalid)?;
        self.0 = rest;
        Ok(v)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Invalid)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    fn short(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }
    fn long(&mut self) -> Result<u64> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    fn sized(&mut self) -> Result<&'a [u8]> {
        let n = self.short()?;
        self.take(n.into())
    }
    fn end(self) -> Result<()> {
        require(self.0.is_empty())
    }
}

#[cfg(test)]
mod tests;
