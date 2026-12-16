use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

use super::Error;

pub(super) const FRAME: usize = 1 << 20;
// The v2 peer advertises 64 MiB. A read-only review does not need that allowance.
const LOGICAL: usize = 4 * FRAME;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chunk<'a> {
    chunk_id: &'a str,
    index: usize,
    count: usize,
    byte_length: usize,
    data: &'a str,
}

fn decode(bytes: &[u8]) -> Result<Value, Error> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| Error::Frame)?;
    if !value["type"].is_string() {
        return Err(Error::Frame);
    }
    Ok(value)
}

pub(super) struct Frames<R> {
    reader: R,
    line: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> Frames<R> {
    pub(super) fn new(reader: R) -> Self {
        Self {
            reader,
            line: Vec::new(),
        }
    }

    async fn physical(&mut self) -> Result<Option<Value>, Error> {
        self.line.clear();
        let n = (&mut self.reader)
            .take(FRAME as u64)
            .read_until(b'\n', &mut self.line)
            .await?;
        if n == 0 {
            return Ok(None);
        }
        if self.line.last() != Some(&b'\n') {
            return Err(Error::Frame);
        }
        decode(&self.line).map(Some)
    }

    pub(super) async fn next(&mut self) -> Result<Option<Value>, Error> {
        let Some(mut part) = self.physical().await? else {
            return Ok(None);
        };
        if part["type"] != "rpc_chunk" {
            return Ok(Some(part));
        }
        let first = Chunk::deserialize(&part).map_err(|_| Error::Frame)?;
        let count = first.count;
        let size = first.byte_length;
        if !(2..=32).contains(&count)
            || !(FRAME..=LOGICAL).contains(&size)
            || first.chunk_id.is_empty()
            || first.chunk_id.len() > 128
        {
            return Err(Error::Frame);
        }
        let id = first.chunk_id.to_owned();
        let mut bytes = Vec::with_capacity(size);
        for index in 0..count {
            if index != 0 {
                part = self.physical().await?.ok_or(Error::Frame)?;
            }
            let chunk = Chunk::deserialize(&part).map_err(|_| Error::Frame)?;
            if part["type"] != "rpc_chunk"
                || chunk.chunk_id != id
                || chunk.index != index
                || chunk.count != count
                || chunk.byte_length != size
                || chunk.data.is_empty()
                || chunk.data.len() > (size - bytes.len()).div_ceil(3) * 4
            {
                return Err(Error::Frame);
            }
            STANDARD
                .decode_vec(chunk.data, &mut bytes)
                .map_err(|_| Error::Frame)?;
            if bytes.len() > size {
                return Err(Error::Frame);
            }
        }
        if bytes.len() != size {
            return Err(Error::Frame);
        }
        let result = decode(&bytes)?;
        if result["type"] == "rpc_chunk" {
            return Err(Error::Frame);
        }
        Ok(Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn orders_whole_frames_and_rejects_repeated_interrupted_and_excessive_chunks() {
        let data = json!({"type":"message_end", "text":"z".repeat(FRAME)});
        let raw = serde_json::to_vec(&data).unwrap();
        let part = |index, id, n, payload: &[u8]| {
            format!(
                "{}\n",
                json!({
                    "type":"rpc_chunk", "chunkId":id, "index":index, "count":2, "byteLength":n,
                    "data":STANDARD.encode(payload)
                })
            )
        };
        let (a, b) = raw.split_at(FRAME / 2);
        let first = part(0, "x", raw.len(), a);
        let complete = first.clone() + &part(1, "x", raw.len(), b);
        assert_eq!(
            Frames::new(complete.as_bytes()).next().await.unwrap(),
            Some(data)
        );
        for broken in [
            String::new(),
            first.clone(),
            part(1, "y", raw.len(), b),
            part(1, "x", raw.len() + 1, b),
            part(1, "x", raw.len(), a),
            "{\"type\":\"ready\"}\n".to_owned(),
        ] {
            let stream = first.clone() + &broken;
            assert!(matches!(
                Frames::new(stream.as_bytes()).next().await,
                Err(Error::Frame)
            ));
        }
        for line in [
            part(0, "x", LOGICAL + 1, a),
            " ".repeat(FRAME) + "\n",
            "{\"type\":\"ready\"}".into(),
        ] {
            assert!(matches!(
                Frames::new(line.as_bytes()).next().await,
                Err(Error::Frame)
            ));
        }
    }
}
