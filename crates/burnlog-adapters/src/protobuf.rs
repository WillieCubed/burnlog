//! Minimal zero-dependency protobuf wire reader for Antigravity `gen_metadata` blobs.

/// A decoded protobuf wire field.
#[derive(Debug, Clone, Copy)]
pub enum WireField<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed64(u64),
    Fixed32(u32),
}

/// Iterator over top-level `(field_number, WireField)` pairs in a protobuf message.
pub struct ProtoIter<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ProtoIter<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut val = 0u64;
        let mut shift = 0u32;
        while self.pos < self.buf.len() {
            let b = self.buf[self.pos];
            self.pos += 1;
            val |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                return Some(val);
            }
            shift += 7;
            if shift >= 70 {
                return None;
            }
        }
        None
    }
}

impl<'a> Iterator for ProtoIter<'a> {
    type Item = (u32, WireField<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let tag = self.read_varint()?;
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 0x07) as u8;
        if field_num == 0 {
            return None;
        }
        match wire_type {
            0 => Some((field_num, WireField::Varint(self.read_varint()?))),
            1 => {
                let end = self.pos.checked_add(8)?;
                if end > self.buf.len() {
                    return None;
                }
                let arr: [u8; 8] = self.buf[self.pos..end].try_into().ok()?;
                self.pos = end;
                Some((field_num, WireField::Fixed64(u64::from_le_bytes(arr))))
            }
            2 => {
                let len = usize::try_from(self.read_varint()?).ok()?;
                let end = self.pos.checked_add(len)?;
                if end > self.buf.len() {
                    return None;
                }
                let slice = &self.buf[self.pos..end];
                self.pos = end;
                Some((field_num, WireField::Bytes(slice)))
            }
            5 => {
                let end = self.pos.checked_add(4)?;
                if end > self.buf.len() {
                    return None;
                }
                let arr: [u8; 4] = self.buf[self.pos..end].try_into().ok()?;
                self.pos = end;
                Some((field_num, WireField::Fixed32(u32::from_le_bytes(arr))))
            }
            _ => None,
        }
    }
}

/// Decoded usage metadata extracted from an Antigravity `gen_metadata.data` row.
#[derive(Debug, Clone, Default)]
pub struct AntigravityGenMeta {
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub text_output_tokens: u64,
    pub model: Option<String>,
    pub model_display: Option<String>,
    pub request_id: Option<String>,
    pub duration_ms: Option<u64>,
    pub step_index: Option<i64>,
}

/// Parse an Antigravity `gen_metadata.data` protobuf blob into structured counters.
pub fn parse_gen_metadata(blob: &[u8]) -> Option<AntigravityGenMeta> {
    let mut inner_bytes = None;
    let mut fallback_req_id = None;
    for (fn_num, field) in ProtoIter::new(blob) {
        match (fn_num, field) {
            (1, WireField::Bytes(b)) => inner_bytes = Some(b),
            (4, WireField::Bytes(b)) => {
                if let Ok(s) = std::str::from_utf8(b) {
                    fallback_req_id = Some(s.to_string());
                }
            }
            _ => {}
        }
    }
    let inner = inner_bytes?;
    let mut meta = AntigravityGenMeta {
        request_id: fallback_req_id,
        ..Default::default()
    };
    let mut ttft_ms = 0u64;
    let mut gen_ms = 0u64;

    for (fn_num, field) in ProtoIter::new(inner) {
        match (fn_num, field) {
            (4, WireField::Bytes(usage)) => parse_usage_submsg(usage, &mut meta),
            (11, WireField::Bytes(dur)) => ttft_ms = parse_duration_ms(dur),
            (12, WireField::Bytes(dur)) => gen_ms = parse_duration_ms(dur),
            (19, WireField::Bytes(b)) => {
                if let Ok(s) = std::str::from_utf8(b)
                    && !s.is_empty()
                {
                    meta.model = Some(s.to_string());
                }
            }
            (20, WireField::Bytes(kv)) => {
                if let Some((k, v)) = parse_kv_entry(kv) {
                    match k {
                        "request_id" if !v.is_empty() => meta.request_id = Some(v.to_string()),
                        "last_step_index" => meta.step_index = v.parse::<i64>().ok(),
                        _ => {}
                    }
                }
            }
            (21, WireField::Bytes(b)) => {
                if let Ok(s) = std::str::from_utf8(b)
                    && !s.is_empty()
                {
                    meta.model_display = Some(s.to_string());
                }
            }
            _ => {}
        }
    }

    let total_dur = ttft_ms.saturating_add(gen_ms);
    if total_dur > 0 {
        meta.duration_ms = Some(total_dur);
    }
    Some(meta)
}

fn parse_usage_submsg(buf: &[u8], meta: &mut AntigravityGenMeta) {
    for (fn_num, field) in ProtoIter::new(buf) {
        if let WireField::Varint(v) = field {
            match fn_num {
                // Antigravity `gen_metadata.field1.field4` wire layout (verified against live DBs):
                // f2 = uncached input tokens, f3 = total output tokens (f9 reasoning + f10 text),
                // f5 = cache_read tokens. f1 is a fixed constant/header count and f6 is a status enum.
                2 => meta.input_tokens = v,
                3 => meta.output_tokens = v,
                5 => meta.cache_read_tokens = v,
                9 => meta.reasoning_tokens = v,
                10 => meta.text_output_tokens = v,
                _ => {}
            }
        }
    }
}

fn parse_duration_ms(buf: &[u8]) -> u64 {
    let mut secs = 0u64;
    let mut nanos = 0u64;
    for (fn_num, field) in ProtoIter::new(buf) {
        if let WireField::Varint(v) = field {
            match fn_num {
                1 => secs = v,
                2 => nanos = v,
                _ => {}
            }
        }
    }
    secs.saturating_mul(1000).saturating_add(nanos / 1_000_000)
}

fn parse_kv_entry(buf: &[u8]) -> Option<(&str, &str)> {
    let mut k = None;
    let mut v = None;
    for (fn_num, field) in ProtoIter::new(buf) {
        match (fn_num, field) {
            (1, WireField::Bytes(b)) => k = std::str::from_utf8(b).ok(),
            (2, WireField::Bytes(b)) => v = std::str::from_utf8(b).ok(),
            _ => {}
        }
    }
    Some((k?, v?))
}

/// Extract timestamp milliseconds from a protobuf Timestamp message (field 1 secs, field 2 nanos)
/// inside an Antigravity `steps.metadata` blob (field 1).
pub fn parse_step_timestamp_ms(metadata_blob: &[u8]) -> i64 {
    for (fn_num, field) in ProtoIter::new(metadata_blob) {
        if fn_num == 1
            && let WireField::Bytes(ts) = field
        {
            let mut secs = 0i64;
            let mut nanos = 0i64;
            for (tfn, tf) in ProtoIter::new(ts) {
                if let WireField::Varint(v) = tf {
                    match tfn {
                        1 => secs = v as i64,
                        2 => nanos = v as i64,
                        _ => {}
                    }
                }
            }
            if secs > 1_000_000_000 {
                return secs * 1000 + nanos / 1_000_000;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn encode_field_varint(num: u32, v: u64, out: &mut Vec<u8>) {
        encode_varint((num as u64) << 3, out);
        encode_varint(v, out);
    }

    fn encode_field_bytes(num: u32, data: &[u8], out: &mut Vec<u8>) {
        encode_varint(((num as u64) << 3) | 2, out);
        encode_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    #[test]
    fn decodes_gen_metadata_usage_model_and_kv() {
        let mut usage = Vec::new();
        encode_field_varint(2, 2400, &mut usage);
        encode_field_varint(3, 1600, &mut usage);
        encode_field_varint(5, 115000, &mut usage);
        encode_field_varint(6, 24, &mut usage);
        encode_field_varint(9, 1000, &mut usage);
        encode_field_varint(10, 600, &mut usage);

        let mut kv = Vec::new();
        encode_field_bytes(1, b"request_id", &mut kv);
        encode_field_bytes(2, b"req-abc-1", &mut kv);

        let mut dur = Vec::new();
        encode_field_varint(1, 2, &mut dur);
        encode_field_varint(2, 500_000_000, &mut dur);

        let mut inner = Vec::new();
        encode_field_bytes(4, &usage, &mut inner);
        encode_field_bytes(11, &dur, &mut inner);
        encode_field_bytes(19, b"model-a", &mut inner);
        encode_field_bytes(20, &kv, &mut inner);

        let mut top = Vec::new();
        encode_field_bytes(1, &inner, &mut top);

        let parsed = parse_gen_metadata(&top).expect("should parse");
        assert_eq!(parsed.input_tokens, 2400);
        assert_eq!(parsed.cache_read_tokens, 115000);
        assert_eq!(parsed.output_tokens, 1600);
        assert_eq!(parsed.cache_write_tokens, 0);
        assert_eq!(parsed.reasoning_tokens, 1000);
        assert_eq!(parsed.text_output_tokens, 600);
        assert_eq!(parsed.model.as_deref(), Some("model-a"));
        assert_eq!(parsed.request_id.as_deref(), Some("req-abc-1"));
        assert_eq!(parsed.duration_ms, Some(2500));
    }

    #[test]
    fn rejects_overflowing_length_and_truncated_fixed_fields() {
        // Field 1, wire type 2 (bytes), length = u64::MAX (ten varint bytes).
        let mut overflow_len = vec![0x0a];
        overflow_len.extend_from_slice(&[0xff; 9]);
        overflow_len.push(0x01);
        assert!(ProtoIter::new(&overflow_len).next().is_none());

        // Field 1, wire type 1 (fixed64) with only 4 bytes available.
        let truncated_f64 = [0x09, 1, 2, 3, 4];
        assert!(ProtoIter::new(&truncated_f64).next().is_none());

        // Field 1, wire type 5 (fixed32) with only 2 bytes available.
        let truncated_f32 = [0x0d, 1, 2];
        assert!(ProtoIter::new(&truncated_f32).next().is_none());
    }
}
