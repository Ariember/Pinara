use pinara_core::{JsonRpcMessage, LspError, LspFrameDecoder, LspFramingLimits, encode_lsp_frame};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

const DEFAULT_READ_BUF_BYTES: usize = 8 * 1024;

/// Async LSP Base Protocol frame reader wrapping any `AsyncRead` (typically child `stdout`).
pub struct LspFrameReader<R> {
    reader: R,
    decoder: LspFrameDecoder,
    read_buf: Vec<u8>,
}

impl<R: AsyncRead + Unpin> LspFrameReader<R> {
    pub fn new(reader: R, limits: LspFramingLimits) -> Self {
        Self::with_read_chunk_size(reader, limits, DEFAULT_READ_BUF_BYTES)
    }

    pub fn with_read_chunk_size(reader: R, limits: LspFramingLimits, chunk_size: usize) -> Self {
        Self {
            reader,
            decoder: LspFrameDecoder::new(limits),
            read_buf: vec![0u8; chunk_size.max(1)],
        }
    }

    /// Reads the next complete frame payload (exact UTF-8 JSON bytes).
    ///
    /// Returns `Ok(None)` on a clean EOF at a frame boundary, `Err(LspError::Framing(_))` on
    /// malformed headers, limit breaches, or truncated EOF mid-frame, and `Err(LspError::Io { .. })`
    /// on underlying pipe read errors.
    pub async fn read_frame(&mut self) -> Result<Option<Vec<u8>>, LspError> {
        loop {
            if let Some(frame) = self.decoder.next_frame()? {
                return Ok(Some(frame));
            }

            let n = self
                .reader
                .read(&mut self.read_buf)
                .await
                .map_err(|err| LspError::Io {
                    message: err.to_string(),
                })?;

            if n == 0 {
                self.decoder.finish_eof()?;
                return Ok(None);
            }

            self.decoder.push(&self.read_buf[..n]);
        }
    }

    /// Reads and parses the next JSON-RPC 2.0 message from the framed stream.
    pub async fn read_message(&mut self) -> Result<Option<JsonRpcMessage>, LspError> {
        let Some(frame) = self.read_frame().await? else {
            return Ok(None);
        };
        let msg = JsonRpcMessage::from_json_bytes(&frame)?;
        Ok(Some(msg))
    }
}

/// Async LSP Base Protocol frame writer wrapping any `AsyncWrite` (typically child `stdin`).
pub struct LspFrameWriter<W> {
    writer: W,
}

impl<W: AsyncWrite + Unpin> LspFrameWriter<W> {
    pub fn new(writer: W) -> Self {
        Self { writer }
    }

    pub async fn write_frame(&mut self, payload: &[u8]) -> Result<(), LspError> {
        let framed = encode_lsp_frame(payload);
        self.writer
            .write_all(&framed)
            .await
            .map_err(|err| LspError::Io {
                message: err.to_string(),
            })?;
        self.writer.flush().await.map_err(|err| LspError::Io {
            message: err.to_string(),
        })
    }

    pub async fn write_message(&mut self, message: &JsonRpcMessage) -> Result<(), LspError> {
        let framed = message.to_frame_bytes()?;
        self.writer
            .write_all(&framed)
            .await
            .map_err(|err| LspError::Io {
                message: err.to_string(),
            })?;
        self.writer.flush().await.map_err(|err| LspError::Io {
            message: err.to_string(),
        })
    }

    pub async fn shutdown(&mut self) -> Result<(), LspError> {
        self.writer.shutdown().await.map_err(|err| LspError::Io {
            message: err.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinara_core::{JsonRpcId, LspFramingError};
    use serde_json::json;

    #[tokio::test]
    async fn async_transport_handles_fragmented_reads_and_coalesced_multi_messages() {
        let (mut tx, rx) = tokio::io::duplex(256);

        let m1 = JsonRpcMessage::request(
            JsonRpcId::Number(1),
            "initialize",
            Some(json!({"root": "E:/STM32 工程/中文目录 🚀"})),
        );
        let m2 = JsonRpcMessage::notification(
            "textDocument/publishDiagnostics",
            Some(json!({"diagnostics": [{"message": "未声明的标识符 GPIOA"}]})),
        );
        let m3 = JsonRpcMessage::response_ok(JsonRpcId::Number(1), serde_json::Value::Null);

        let f1 = m1.to_frame_bytes().unwrap();
        let f2 = m2.to_frame_bytes().unwrap();
        let f3 = m3.to_frame_bytes().unwrap();

        let writer_task = tokio::spawn(async move {
            // Split first frame right across the header/body boundary and mid-UTF-8 character.
            let split1 = 10;
            let split2 = f1.len() - 5;
            tx.write_all(&f1[..split1]).await.unwrap();
            tx.flush().await.unwrap();
            tokio::task::yield_now().await;

            tx.write_all(&f1[split1..split2]).await.unwrap();
            tx.flush().await.unwrap();
            tokio::task::yield_now().await;

            // Coalesce remainder of f1 + full f2 + full f3 into a single write.
            let mut batch = Vec::new();
            batch.extend_from_slice(&f1[split2..]);
            batch.extend_from_slice(&f2);
            batch.extend_from_slice(&f3);
            tx.write_all(&batch).await.unwrap();
            tx.shutdown().await.unwrap();
        });

        // Force tiny 3-byte pipe reads to exercise worst-case fragmentation.
        let mut reader = LspFrameReader::with_read_chunk_size(rx, LspFramingLimits::default(), 3);
        let got1 = reader.read_message().await.unwrap().expect("m1");
        let got2 = reader.read_message().await.unwrap().expect("m2");
        let got3 = reader.read_message().await.unwrap().expect("m3");
        assert!(reader.read_message().await.unwrap().is_none());

        writer_task.await.unwrap();
        assert_eq!(got1, m1);
        assert_eq!(got2, m2);
        assert_eq!(got3, m3);
    }

    #[tokio::test]
    async fn async_reader_reports_truncated_eof_as_framing_error() {
        let (mut tx, rx) = tokio::io::duplex(64);
        tx.write_all(b"Content-Length: 50\r\n\r\n{\"jsonrpc\":\"2.0\"")
            .await
            .unwrap();
        tx.shutdown().await.unwrap();

        let mut reader = LspFrameReader::new(rx, LspFramingLimits::default());
        let err = reader.read_message().await.unwrap_err();
        assert_eq!(
            err,
            LspError::Framing(LspFramingError::UnexpectedEofInBody {
                expected: 50,
                received: 16
            })
        );
    }
}
