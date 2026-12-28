//! APK signing certificate extraction (SHA-256 of the signer certificate DER).
//!
//! Full cryptographic verification of the APK signature is intentionally NOT
//! done here — Android's package manager verifies signatures during install.
//! apkpm extracts the signing certificate to pin and compare identities:
//!
//! 1. APK Signing Block (v2 / v3 / v3.1), preferred order v3.1 -> v3 -> v2.
//! 2. Fallback to v1 (JAR) signatures: `META-INF/*.RSA|*.DSA|*.EC`, from which
//!    the first X.509 certificate of the PKCS#7 SignedData is parsed (minimal
//!    DER walk, best effort).

use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};

use crate::util::sha256_hex;

pub const SIG_BLOCK_MAGIC: &[u8; 16] = b"APK Sig Block 42";
pub const ID_V31: u32 = 0x1b93_ad61;
pub const ID_V3: u32 = 0xf053_68c0;
pub const ID_V2: u32 = 0x7109_871a;

/// SHA-256 (lowercase hex) of the first signer certificate of an APK file.
pub fn cert_sha256_from_file(path: &Path) -> Result<String> {
    let data = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    cert_sha256_from_bytes(&data)
}

/// SHA-256 (lowercase hex) of the first signer certificate in APK bytes.
pub fn cert_sha256_from_bytes(data: &[u8]) -> Result<String> {
    let der = cert_der_from_bytes(data)?;
    Ok(sha256_hex(&der))
}

/// Extract the raw DER bytes of the first signer certificate.
pub fn cert_der_from_bytes(data: &[u8]) -> Result<Vec<u8>> {
    let eocd = find_eocd(data).ok_or_else(|| anyhow!("not a valid APK/ZIP: EOCD not found"))?;
    let cd_size = read_u32_le(data, eocd + 12).unwrap_or(0);
    let cd_offset = read_u32_le(data, eocd + 16).unwrap_or(0);
    if cd_offset == u32::MAX || cd_size == u32::MAX {
        bail!("ZIP64 APKs are not supported");
    }
    let cd_offset = cd_offset as usize;
    if cd_offset > data.len() || cd_offset + cd_size as usize > data.len() {
        bail!("corrupt ZIP: central directory out of bounds");
    }
    match signing_block_cert(data, cd_offset)? {
        Some(cert) => Ok(cert),
        None => v1_cert(data),
    }
}

fn read_u16_le(data: &[u8], pos: usize) -> Option<u16> {
    let b = data.get(pos..pos + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}
fn read_u32_le(data: &[u8], pos: usize) -> Option<u32> {
    let b = data.get(pos..pos + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
fn read_u64_le(data: &[u8], pos: usize) -> Option<u64> {
    let b = data.get(pos..pos + 8)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

/// Locate the End of Central Directory record scanning backwards over the
/// last min(len, 65557) bytes.
pub fn find_eocd(data: &[u8]) -> Option<usize> {
    if data.len() < 22 {
        return None;
    }
    let start = data.len().saturating_sub(65557);
    let mut i = data.len() - 22;
    let mut fallback = None;
    loop {
        if &data[i..i + 4] == b"PK\x05\x06" {
            if let Some(comment_len) = read_u16_le(data, i + 20) {
                let end = i + 22 + comment_len as usize;
                if end == data.len() {
                    return Some(i);
                }
                if fallback.is_none() && end < data.len() {
                    fallback = Some(i);
                }
            }
        }
        if i == start {
            break;
        }
        i -= 1;
    }
    fallback
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }
    fn read_bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.remaining() < n {
            return None;
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Some(s)
    }
    fn read_u32(&mut self) -> Option<u32> {
        let b = self.read_bytes(4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    /// Length-prefixed (u32 LE) byte sequence.
    fn read_lp(&mut self) -> Option<&'a [u8]> {
        let len = self.read_u32()? as usize;
        self.read_bytes(len)
    }
}

/// Parse the APK Signing Block before the central directory.
/// Returns `Ok(None)` when no signing block is present (caller falls back to v1).
fn signing_block_cert(data: &[u8], cd_offset: usize) -> Result<Option<Vec<u8>>> {
    if cd_offset < 24 {
        return Ok(None);
    }
    if &data[cd_offset - 16..cd_offset] != SIG_BLOCK_MAGIC {
        return Ok(None);
    }
    let footer_size = read_u64_le(data, cd_offset - 24)
        .ok_or_else(|| anyhow!("corrupt APK Signing Block: missing size"))?;
    if footer_size < 24 || footer_size > (cd_offset as u64 - 8) {
        bail!("corrupt APK Signing Block: invalid size {}", footer_size);
    }
    let block_start = cd_offset - (footer_size as usize + 8);
    let header_size = read_u64_le(data, block_start)
        .ok_or_else(|| anyhow!("corrupt APK Signing Block: missing header size"))?;
    if header_size != footer_size {
        bail!(
            "corrupt APK Signing Block: header size {} != footer size {}",
            header_size,
            footer_size
        );
    }
    let pairs_start = block_start + 8;
    let pairs_end = cd_offset - 24;
    let mut pairs: Vec<(u32, &[u8])> = Vec::new();
    let mut pos = pairs_start;
    while pos < pairs_end {
        if pairs_end - pos < 8 {
            bail!("corrupt APK Signing Block: truncated pair length");
        }
        let len = read_u64_le(data, pos).unwrap();
        if len < 4 || len > (pairs_end - pos - 8) as u64 {
            bail!("corrupt APK Signing Block: invalid pair length {}", len);
        }
        let len = len as usize;
        let id = read_u32_le(data, pos + 8).unwrap();
        let value = &data[pos + 12..pos + 8 + len];
        pairs.push((id, value));
        pos += 8 + len;
    }
    if pos != pairs_end {
        bail!("corrupt APK Signing Block: pair data overruns block");
    }
    for (id, name) in [(ID_V31, "v3.1"), (ID_V3, "v3"), (ID_V2, "v2")] {
        if let Some((_, value)) = pairs.iter().find(|(pid, _)| *pid == id) {
            let is_v3 = id != ID_V2;
            return parse_scheme_value(value, is_v3)
                .map(Some)
                .with_context(|| format!("corrupt APK Signature Scheme {} block", name));
        }
    }
    Ok(None)
}

fn parse_scheme_value(value: &[u8], v3: bool) -> Result<Vec<u8>> {
    let mut r = Reader::new(value);
    let signers = r
        .read_lp()
        .ok_or_else(|| anyhow!("truncated signers sequence"))?;
    let mut sr = Reader::new(signers);
    let signer = sr.read_lp().ok_or_else(|| anyhow!("missing signer"))?;
    parse_signer(signer, v3)
}

fn parse_signer(signer: &[u8], v3: bool) -> Result<Vec<u8>> {
    let mut r = Reader::new(signer);
    let signed_data = r
        .read_lp()
        .ok_or_else(|| anyhow!("truncated signed data"))?;
    if v3 {
        let _min_sdk = r.read_u32().ok_or_else(|| anyhow!("missing minSdk"))?;
        let _max_sdk = r.read_u32().ok_or_else(|| anyhow!("missing maxSdk"))?;
    }
    let _signatures = r.read_lp().ok_or_else(|| anyhow!("truncated signatures"))?;
    let _public_key = r.read_lp().ok_or_else(|| anyhow!("truncated public key"))?;

    let mut sd = Reader::new(signed_data);
    let _digests = sd.read_lp().ok_or_else(|| anyhow!("truncated digests"))?;
    let certificates = sd
        .read_lp()
        .ok_or_else(|| anyhow!("truncated certificates"))?;
    let mut cr = Reader::new(certificates);
    let cert = cr
        .read_lp()
        .ok_or_else(|| anyhow!("missing first certificate"))?;
    if cert.is_empty() {
        bail!("empty signer certificate");
    }
    Ok(cert.to_vec())
}

/// v1 (JAR) signature fallback: first `META-INF/*.RSA|*.DSA|*.EC` block parsed
/// as PKCS#7 SignedData, first certificate returned as DER.
fn v1_cert(data: &[u8]) -> Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(data))
        .map_err(|e| anyhow!("cannot open APK as ZIP for v1 signature: {}", e))?;
    let mut candidates: Vec<(String, usize)> = Vec::new();
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| anyhow!("cannot read ZIP entry {}: {}", i, e))?;
        let name = entry.name().to_string();
        if let Some(rest) = name.strip_prefix("META-INF/") {
            if !rest.contains('/') {
                let upper = rest.to_ascii_uppercase();
                if upper.ends_with(".RSA") || upper.ends_with(".DSA") || upper.ends_with(".EC") {
                    candidates.push((name, i));
                }
            }
        }
    }
    candidates.sort();
    let (name, idx) = candidates.into_iter().next().ok_or_else(|| {
        anyhow!("no APK signature found (no v2/v3 block and no v1 signature files)")
    })?;
    let mut entry = archive
        .by_index(idx)
        .map_err(|e| anyhow!("cannot read v1 signature {}: {}", name, e))?;
    if entry.size() > 16 * 1024 * 1024 {
        bail!("v1 signature block {} is too large", name);
    }
    let mut der_bytes = Vec::new();
    entry
        .read_to_end(&mut der_bytes)
        .map_err(|e| anyhow!("cannot read v1 signature {}: {}", name, e))?;
    parse_pkcs7_first_cert(&der_bytes)
        .with_context(|| format!("invalid v1 PKCS#7 signature in {}", name))
}

/// Minimal DER parser for PKCS#7 SignedData -> first X.509 certificate DER.
fn parse_pkcs7_first_cert(data: &[u8]) -> Result<Vec<u8>> {
    let (tag, content, _raw) = der_tlv(data)?;
    if tag != 0x30 {
        bail!("ContentInfo is not a SEQUENCE");
    }
    let mut pos = 0;
    let (tag, oid, _raw) = der_tlv(&content[pos..])?;
    if tag != 0x06 {
        bail!("ContentInfo.contentType is not an OID");
    }
    const SIGNED_DATA_OID: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
    if oid != SIGNED_DATA_OID {
        bail!("ContentInfo is not SignedData");
    }
    pos += raw_len(&content[pos..])?;
    let (tag, explicit, _raw) = der_tlv(&content[pos..])?;
    if tag != 0xA0 {
        bail!("ContentInfo content is not [0] EXPLICIT");
    }
    let (tag, signed_data, _raw) = der_tlv(explicit)?;
    if tag != 0x30 {
        bail!("SignedData is not a SEQUENCE");
    }
    let mut sd = signed_data;
    // version INTEGER
    let (tag, _v, raw) = der_tlv(sd)?;
    if tag != 0x02 {
        bail!("SignedData.version is not an INTEGER");
    }
    sd = &sd[raw.len()..];
    // digestAlgorithms SET
    let (tag, _d, raw) = der_tlv(sd)?;
    if tag != 0x31 {
        bail!("SignedData.digestAlgorithms is not a SET");
    }
    sd = &sd[raw.len()..];
    // encapContentInfo SEQUENCE
    let (tag, _c, raw) = der_tlv(sd)?;
    if tag != 0x30 {
        bail!("SignedData.encapContentInfo is not a SEQUENCE");
    }
    sd = &sd[raw.len()..];
    if sd.is_empty() {
        bail!("PKCS#7 SignedData has no certificates");
    }
    let (tag, certs, _raw) = der_tlv(sd)?;
    if tag != 0xA0 && tag != 0x31 {
        bail!("PKCS#7 SignedData has no certificates (tag 0x{:02x})", tag);
    }
    // CertificateChoices: take the first SEQUENCE (X.509 Certificate).
    let (ctag, _cval, craw) =
        der_tlv(certs).map_err(|_| anyhow!("PKCS#7 certificates field is empty"))?;
    if ctag != 0x30 {
        bail!(
            "first certificate is not an X.509 SEQUENCE (tag 0x{:02x})",
            ctag
        );
    }
    Ok(craw.to_vec())
}

fn raw_len(data: &[u8]) -> Result<usize> {
    let (_, _, raw) = der_tlv(data)?;
    Ok(raw.len())
}

/// Read one DER TLV at the start of `data`. Returns (tag, value, raw_tlv).
fn der_tlv(data: &[u8]) -> Result<(u8, &[u8], &[u8])> {
    if data.len() < 2 {
        bail!("truncated DER element");
    }
    let tag = data[0];
    if tag & 0x1f == 0x1f {
        bail!("unsupported high-tag-number DER element");
    }
    let first = data[1];
    let (len, header_len) = if first < 0x80 {
        (first as usize, 2usize)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 {
            bail!("indefinite DER length is not allowed");
        }
        if n > 4 {
            bail!("DER length too large");
        }
        if data.len() < 2 + n {
            bail!("truncated DER length");
        }
        let mut len = 0usize;
        for b in &data[2..2 + n] {
            len = (len << 8) | (*b as usize);
        }
        (len, 2 + n)
    };
    let end = header_len
        .checked_add(len)
        .ok_or_else(|| anyhow!("DER length overflow"))?;
    if end > data.len() {
        bail!(
            "truncated DER value (need {} bytes, have {})",
            len,
            data.len() - header_len
        );
    }
    Ok((tag, &data[header_len..end], &data[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn lp(data: &[u8]) -> Vec<u8> {
        let mut v = (data.len() as u32).to_le_bytes().to_vec();
        v.extend_from_slice(data);
        v
    }

    /// Build a minimal APK-signing-block scheme value containing one signer
    /// with the given certificate DER.
    pub fn scheme_value(cert: &[u8], v3: bool) -> Vec<u8> {
        let certs = lp(&lp(cert));
        let mut signed_data = lp(&lp(&[])); // digests (empty)
        signed_data.extend_from_slice(&certs);
        if v3 {
            signed_data.extend_from_slice(&0u32.to_le_bytes());
            signed_data.extend_from_slice(&36u32.to_le_bytes());
            signed_data.extend_from_slice(&lp(&[]));
        } else {
            signed_data.extend_from_slice(&lp(&[]));
        }
        let mut signer = lp(&signed_data);
        if v3 {
            signer.extend_from_slice(&24u32.to_le_bytes());
            signer.extend_from_slice(&36u32.to_le_bytes());
        }
        signer.extend_from_slice(&lp(&lp(&[1, 2, 3]))); // signatures
        signer.extend_from_slice(&lp(&[4, 5, 6])); // public key
        let signers = lp(&signer);
        lp(&signers)
    }

    pub fn signing_block(pairs: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (id, value) in pairs {
            let len = (4 + value.len()) as u64;
            body.extend_from_slice(&len.to_le_bytes());
            body.extend_from_slice(&id.to_le_bytes());
            body.extend_from_slice(value);
        }
        let size = (body.len() + 8 + 16) as u64;
        let mut out = Vec::new();
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&body);
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(SIG_BLOCK_MAGIC);
        out
    }

    /// Build a tiny zip (stored) with optional signing block and optional v1 entries.
    pub fn build_apk_with_block(signing: Option<&[u8]>, extra: &[(&str, &[u8])]) -> Vec<u8> {
        // Build using the zip crate in stored mode.
        use std::io::Cursor;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("AndroidManifest.xml", opts).unwrap();
            zw.write_all(b"manifest").unwrap();
            for (name, data) in extra {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(data).unwrap();
            }
            zw.finish().unwrap();
        }
        let mut bytes = buf.into_inner();
        let eocd = find_eocd(&bytes).unwrap();
        let cd_size = read_u32_le(&bytes, eocd + 12).unwrap() as usize;
        let cd_offset = read_u32_le(&bytes, eocd + 16).unwrap() as usize;
        if let Some(block) = signing {
            let mut new_bytes = Vec::with_capacity(bytes.len() + block.len());
            new_bytes.extend_from_slice(&bytes[..cd_offset]);
            new_bytes.extend_from_slice(block);
            new_bytes.extend_from_slice(&bytes[cd_offset..]);
            bytes = new_bytes;
            // Patch EOCD central directory offset.
            let new_eocd = eocd + block.len();
            let new_cd_offset = (cd_offset + block.len()) as u32;
            bytes[new_eocd + 16..new_eocd + 20].copy_from_slice(&new_cd_offset.to_le_bytes());
            assert_eq!(
                cd_size,
                read_u32_le(&bytes, new_eocd + 12).unwrap() as usize
            );
        }
        bytes
    }

    fn der_tlv_bytes(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = content.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len < 0x100 {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xff) as u8);
        }
        out.extend_from_slice(content);
        out
    }

    fn fake_cert_der(seed: u8) -> Vec<u8> {
        let mut inner = vec![0x02, 0x01, seed];
        inner.extend_from_slice(b"\x30\x03\x02\x01\x01");
        der_tlv_bytes(0x30, &inner)
    }

    fn pkcs7_with_cert(cert: &[u8]) -> Vec<u8> {
        let oid = der_tlv_bytes(
            0x06,
            &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02],
        );
        let version = der_tlv_bytes(0x02, &[1]);
        let digest_algs = der_tlv_bytes(0x31, &[]);
        let econtent = der_tlv_bytes(0x30, &[]);
        let certs = der_tlv_bytes(0xA0, cert);
        let mut sd_content = Vec::new();
        sd_content.extend_from_slice(&version);
        sd_content.extend_from_slice(&digest_algs);
        sd_content.extend_from_slice(&econtent);
        sd_content.extend_from_slice(&certs);
        let signed_data = der_tlv_bytes(0x30, &sd_content);
        let explicit = der_tlv_bytes(0xA0, &signed_data);
        let mut ci = Vec::new();
        ci.extend_from_slice(&oid);
        ci.extend_from_slice(&explicit);
        der_tlv_bytes(0x30, &ci)
    }

    #[test]
    fn v2_extracts_first_cert() {
        let cert = fake_cert_der(7);
        let block = signing_block(&[(ID_V2, scheme_value(&cert, false))]);
        let apk = build_apk_with_block(Some(&block), &[]);
        assert_eq!(cert_der_from_bytes(&apk).unwrap(), cert);
        assert_eq!(cert_sha256_from_bytes(&apk).unwrap(), sha256_hex(&cert));
    }

    #[test]
    fn v3_extracts_cert_and_priority_over_v2() {
        let cert2 = fake_cert_der(1);
        let cert3 = fake_cert_der(2);
        let block = signing_block(&[
            (ID_V2, scheme_value(&cert2, false)),
            (ID_V3, scheme_value(&cert3, true)),
        ]);
        let apk = build_apk_with_block(Some(&block), &[]);
        assert_eq!(cert_der_from_bytes(&apk).unwrap(), cert3);
    }

    #[test]
    fn v31_has_highest_priority() {
        let cert2 = fake_cert_der(1);
        let cert3 = fake_cert_der(2);
        let cert31 = fake_cert_der(3);
        let block = signing_block(&[
            (ID_V2, scheme_value(&cert2, false)),
            (ID_V3, scheme_value(&cert3, true)),
            (ID_V31, scheme_value(&cert31, true)),
        ]);
        let apk = build_apk_with_block(Some(&block), &[]);
        assert_eq!(cert_der_from_bytes(&apk).unwrap(), cert31);
    }

    #[test]
    fn v1_fallback_pkcs7() {
        let cert = fake_cert_der(9);
        let sig = pkcs7_with_cert(&cert);
        let apk = build_apk_with_block(None, &[("META-INF/CERT.RSA", &sig)]);
        assert_eq!(cert_der_from_bytes(&apk).unwrap(), cert);
        assert_eq!(cert_sha256_from_bytes(&apk).unwrap(), sha256_hex(&cert));
    }

    #[test]
    fn v1_ignores_sf_mf_and_handles_long_lengths() {
        // Certificate larger than 255 bytes to exercise 0x82 DER length encoding.
        let mut inner = vec![0x02, 0x01, 0x42];
        inner.extend(std::iter::repeat_n(0xABu8, 400));
        let cert = der_tlv_bytes(0x30, &inner);
        let sig = pkcs7_with_cert(&cert);
        let apk = build_apk_with_block(
            None,
            &[
                ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\n"),
                ("META-INF/CERT.SF", b"Signature-Version: 1.0\n"),
                ("META-INF/CERT.RSA", &sig),
            ],
        );
        assert_eq!(cert_der_from_bytes(&apk).unwrap(), cert);
    }

    #[test]
    fn corrupted_signing_block_is_error_not_panic() {
        let cert = fake_cert_der(1);
        let mut block = signing_block(&[(ID_V2, scheme_value(&cert, false))]);
        // Corrupt pair length field.
        block[0..8].copy_from_slice(&999u64.to_le_bytes());
        let apk = build_apk_with_block(Some(&block), &[]);
        let err = cert_der_from_bytes(&apk).unwrap_err();
        assert!(
            format!("{:#}", err).contains("APK Signing Block"),
            "{err:#}"
        );

        // Corrupt scheme value: truncate signer data.
        let block = signing_block(&[(ID_V2, vec![1, 2, 3])]);
        let apk = build_apk_with_block(Some(&block), &[]);
        let err = cert_der_from_bytes(&apk).unwrap_err();
        assert!(format!("{:#}", err).contains("v2"), "{err:#}");
    }

    #[test]
    fn bad_inputs_are_errors() {
        assert!(cert_der_from_bytes(b"").is_err());
        assert!(cert_der_from_bytes(b"not a zip at all, definitely not").is_err());
        // Empty zip without signature.
        let apk = build_apk_with_block(None, &[]);
        let err = cert_der_from_bytes(&apk).unwrap_err();
        assert!(format!("{:#}", err).contains("no APK signature"), "{err:#}");
        // Bad PKCS7.
        let apk = build_apk_with_block(None, &[("META-INF/CERT.RSA", b"garbage")]);
        assert!(cert_der_from_bytes(&apk).is_err());
    }

    #[test]
    fn truncated_der_lengths_are_rejected() {
        assert!(der_tlv(&[0x30]).is_err());
        assert!(der_tlv(&[0x30, 0x82, 0x01]).is_err());
        assert!(der_tlv(&[0x30, 0x80, 0x00]).is_err());
        assert!(der_tlv(&[0x30, 0x05, 0x01, 0x02]).is_err());
        assert!(der_tlv(&[0x1f, 0x01, 0x00]).is_err());
    }

    #[test]
    fn pkcs7_rejects_non_signed_data() {
        let oid = der_tlv_bytes(
            0x06,
            &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01],
        );
        let ci = der_tlv_bytes(0x30, &oid);
        assert!(parse_pkcs7_first_cert(&ci).is_err());
        let empty = der_tlv_bytes(0x30, &[]);
        assert!(parse_pkcs7_first_cert(&empty).is_err());
    }
}
