use crate::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use jpeg_encoder::{ColorType, Encoder};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
};

const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_DIMENSION: u16 = 4096;

pub(crate) fn capture(id: &str, screenshot: bool) -> Result<()> {
    let mut command = Command::new("podman");
    command.args([
        "exec",
        "-i",
        "--user",
        "abc",
        id,
        "/usr/bin/python3",
        "-u",
        "-c",
        include_str!("viewer.py"),
    ]);
    if screenshot {
        command.arg("screenshot").stdin(Stdio::null());
    }
    let mut child = command.stdout(Stdio::piped()).spawn()?;
    let mut reader = BufReader::new(child.stdout.take().expect("viewer stdout is piped"));
    let result = if screenshot {
        write_screenshot(&mut reader, &mut io::stdout().lock())
    } else {
        forward_frames(&mut reader, &mut io::stdout().lock())
    };
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    if !status.success() {
        return Err(format!("The desktop capture process exited ({status}).").into());
    }
    Ok(())
}

fn write_screenshot(input: &mut impl Read, output: &mut impl Write) -> Result<()> {
    let mut header = [0; 5];
    input.read_exact(&mut header)?;
    let size = u32::from_be_bytes(header[1..].try_into()?) as usize;
    if header[0] == b'E' && size <= 1024 {
        let mut message = vec![0; size];
        input.read_exact(&mut message)?;
        return Err(String::from_utf8_lossy(&message).into_owned().into());
    }
    if header[0] != b'R' {
        return Err("Invalid desktop screenshot frame.".into());
    }
    let mut jpeg = Vec::new();
    let (width, height) = encode_raw_frame(input, size, &mut Vec::new(), &mut jpeg)?;
    serde_json::to_writer(
        output,
        &serde_json::json!({
            "action": "screenshot",
            "width": width,
            "height": height,
            "image": STANDARD.encode(jpeg),
        }),
    )?;
    Ok(())
}

fn forward_frames(input: &mut impl BufRead, output: &mut impl Write) -> Result<()> {
    let mut frame = Vec::new();
    let mut pixels = Vec::new();
    while !input.fill_buf()?.is_empty() {
        let mut header = [0; 5];
        input.read_exact(&mut header)?;
        let size = u32::from_be_bytes(header[1..].try_into()?) as usize;
        let tag = match header[0] {
            b'R' => {
                encode_raw_frame(input, size, &mut pixels, &mut frame)?;
                b'J'
            }
            tag @ (b'J' | b'S' | b'E') if size <= MAX_FRAME => {
                frame.resize(size, 0);
                input.read_exact(&mut frame)?;
                tag
            }
            _ => return Err("Invalid desktop capture frame.".into()),
        };
        if frame.len() > MAX_FRAME {
            return Err("The desktop image is too large to stream.".into());
        }
        output.write_all(&[tag])?;
        output.write_all(&(frame.len() as u32).to_be_bytes())?;
        output.write_all(&frame)?;
        output.flush()?;
    }
    Ok(())
}

fn encode_raw_frame(
    input: &mut impl Read,
    size: usize,
    pixels: &mut Vec<u8>,
    frame: &mut Vec<u8>,
) -> Result<(u16, u16)> {
    let mut format = [0; 5];
    if size < format.len() {
        return Err("Invalid desktop image size.".into());
    }
    input.read_exact(&mut format)?;
    let width = u16::from_be_bytes([format[0], format[1]]);
    let height = u16::from_be_bytes([format[2], format[3]]);
    let channels = format[4];
    let color = match channels {
        3 => ColorType::Rgb,
        4 => ColorType::Rgba,
        _ => return Err("Unsupported desktop pixel format.".into()),
    };
    let pixel_bytes = usize::from(width) * usize::from(height) * usize::from(channels);
    if !(1..=MAX_DIMENSION).contains(&width)
        || !(1..=MAX_DIMENSION).contains(&height)
        || size - format.len() != pixel_bytes
    {
        return Err("Invalid desktop image size.".into());
    }
    pixels.resize(pixel_bytes, 0);
    input.read_exact(pixels)?;
    frame.clear();
    Encoder::new(frame, 78).encode(pixels, width, height, color)?;
    Ok((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_capture_is_sent_as_jpeg_and_idle_frames_pass_through() {
        let mut input = b"R\0\0\0\x0b\0\x02\0\x01\x03\xff\0\0\0\xff\0S\0\0\0\0".as_slice();
        let mut output = Vec::new();
        forward_frames(&mut input, &mut output).unwrap();
        assert_eq!(output[0], b'J');
        let length = u32::from_be_bytes(output[1..5].try_into().unwrap()) as usize;
        assert_eq!(&output[5..7], b"\xff\xd8");
        assert_eq!(&output[5 + length - 2..5 + length], b"\xff\xd9");
        assert_eq!(&output[5 + length..], b"S\0\0\0\0");
    }

    #[test]
    fn raw_capture_rejects_invalid_dimensions_and_lengths() {
        let mut output = Vec::new();
        for mut frame in [
            b"R\0\0\0\x08\x10\x01\0\x01\x03\0\0\0".as_slice(),
            b"R\0\0\0\x08\0\x02\0\x01\x03\0\0\0".as_slice(),
        ] {
            assert!(forward_frames(&mut frame, &mut output).is_err());
            assert!(output.is_empty());
        }
    }
}
