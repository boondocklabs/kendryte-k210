//! Bounded HTTP/JSON handling for the weather example; no allocation.
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Error {
    Headers,
    Status,
    Encoding,
    Truncated,
    Length,
    Json,
    Values,
}
#[derive(Deserialize)]
struct Response<'a> {
    #[serde(borrow)]
    current: Current<'a>,
}
#[derive(Deserialize)]
struct Current<'a> {
    time: &'a str,
    temperature_2m: f32,
    apparent_temperature: f32,
    relative_humidity_2m: u8,
    wind_speed_10m: f32,
    weather_code: u8,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weather {
    pub temperature: f32,
    pub feels_like: f32,
    pub humidity: u8,
    pub wind: f32,
    pub code: u8,
    pub time: [u8; 16],
}
impl Weather {
    pub fn time(&self) -> &str {
        core::str::from_utf8(&self.time).unwrap_or("unknown time")
    }
    pub fn description(&self) -> &'static str {
        match self.code {
            0 => "Clear sky",
            1 => "Mainly clear",
            2 => "Partly cloudy",
            3 => "Overcast",
            45 | 48 => "Fog",
            51 | 53 | 55 => "Drizzle",
            56 | 57 => "Freezing drizzle",
            61 | 63 | 65 => "Rain",
            66 | 67 => "Freezing rain",
            71 | 73 | 75 | 77 => "Snow",
            80..=82 => "Rain showers",
            85 | 86 => "Snow showers",
            95..=99 => "Thunderstorm",
            _ => "Unknown conditions",
        }
    }
}
pub fn parse_json(body: &[u8]) -> Result<Weather, Error> {
    let (value, used): (Response<'_>, _) =
        serde_json_core::from_slice(body).map_err(|_| Error::Json)?;
    if !body[used..].iter().all(u8::is_ascii_whitespace) {
        return Err(Error::Json);
    }
    let c = value.current;
    if !(-100.0..=80.0).contains(&c.temperature_2m)
        || !(-150.0..=100.0).contains(&c.apparent_temperature)
        || !(0.0..=500.0).contains(&c.wind_speed_10m)
        || c.relative_humidity_2m > 100
        || c.weather_code > 99
        || c.time.len() != 16
        || !c.time.is_ascii()
        || c.time.as_bytes()[10] != b'T'
    {
        return Err(Error::Values);
    }
    let mut time = [0; 16];
    time.copy_from_slice(c.time.as_bytes());
    Ok(Weather {
        temperature: c.temperature_2m,
        feels_like: c.apparent_temperature,
        humidity: c.relative_humidity_2m,
        wind: c.wind_speed_10m,
        code: c.weather_code,
        time,
    })
}
fn crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(2).position(|b| b == b"\r\n")
}
/// Consume a complete EOF-delimited HTTP response. Decode chunked data in place.
/// Only identity content encoding is accepted; bounds are checked before copies.
pub fn http_body(response: &mut [u8]) -> Result<&[u8], Error> {
    let start = response
        .windows(4)
        .position(|b| b == b"\r\n\r\n")
        .ok_or(Error::Headers)?
        + 4;
    let headers = core::str::from_utf8(&response[..start]).map_err(|_| Error::Headers)?;
    let mut lines = headers.split("\r\n");
    let mut status = lines.next().ok_or(Error::Headers)?.split_whitespace();
    if !matches!(status.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
        return Err(Error::Headers);
    }
    if status.next() != Some("200") {
        return Err(Error::Status);
    }
    let mut length = None;
    let mut chunked = false;
    for line in lines.filter(|l| !l.is_empty()) {
        let (key, value) = line.split_once(':').ok_or(Error::Headers)?;
        let value = value.trim();
        if key.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) || value.is_empty() {
                return Err(Error::Length);
            }
            length = Some(value.parse::<usize>().map_err(|_| Error::Length)?);
        }
        if key.eq_ignore_ascii_case("Transfer-Encoding") {
            if chunked || !value.eq_ignore_ascii_case("chunked") {
                return Err(Error::Encoding);
            }
            chunked = true;
        }
        if key.eq_ignore_ascii_case("Content-Encoding") && !value.eq_ignore_ascii_case("identity") {
            return Err(Error::Encoding);
        }
    }
    if chunked && length.is_some() {
        return Err(Error::Headers);
    }
    if !chunked {
        let body = &response[start..];
        if length.is_some_and(|n| n != body.len()) {
            return Err(Error::Truncated);
        }
        return Ok(body);
    }
    let mut input = start;
    let mut output = start;
    loop {
        let end = input + crlf(&response[input..]).ok_or(Error::Truncated)?;
        let digits = response[input..end].split(|&b| b == b';').next().unwrap();
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_hexdigit) {
            return Err(Error::Length);
        }
        let text = core::str::from_utf8(digits).map_err(|_| Error::Length)?;
        let count = usize::from_str_radix(text, 16).map_err(|_| Error::Length)?;
        input = end + 2;
        if count == 0 {
            // Optional trailers are headers, terminated by an empty CRLF line.
            loop {
                let end = input + crlf(&response[input..]).ok_or(Error::Truncated)?;
                if end == input {
                    if end + 2 != response.len() {
                        return Err(Error::Length);
                    }
                    return Ok(&response[start..output]);
                }
                if !response[input..end].contains(&b':') {
                    return Err(Error::Headers);
                }
                input = end + 2;
            }
        }
        let end = input.checked_add(count).ok_or(Error::Length)?;
        if end.checked_add(2).is_none_or(|n| n > response.len())
            || &response[end..end + 2] != b"\r\n"
        {
            return Err(Error::Truncated);
        }
        response.copy_within(input..end, output);
        output += count;
        input = end + 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const JSON: &[u8]=br#"{"current_units":{"temperature_2m":"\u00b0C"},"current":{"time":"2026-10-30T10:30","temperature_2m":-2.5,"apparent_temperature":-5.2,"relative_humidity_2m":85,"wind_speed_10m":5.5,"weather_code":3}}"#;
    #[test]
    fn real_schema_negative_temperature_and_unknown_fields() {
        let w = parse_json(JSON).unwrap();
        assert_eq!(w.temperature, -2.5);
        assert_eq!(w.humidity, 85);
        assert_eq!(w.time(), "2026-10-30T10:30");
        assert_eq!(w.description(), "Overcast");
        assert_eq!(parse_json(b"{}"), Err(Error::Json));
    }
    #[test]
    fn length_close_and_chunked_framing() {
        let mut raw = *b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nabc";
        assert_eq!(http_body(&mut raw), Ok(&b"abc"[..]));
        let mut raw = *b"HTTP/1.0 200 OK\r\nContent-Length: 3\r\n\r\nabc";
        assert_eq!(http_body(&mut raw), Ok(&b"abc"[..]));
        let mut raw=*b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2;x=y\r\nab\r\n1\r\nc\r\n0\r\nX-End: yes\r\n\r\n";
        assert_eq!(http_body(&mut raw), Ok(&b"abc"[..]));
    }
    #[test]
    fn rejects_bad_status_encoding_lengths_and_incomplete_chunks() {
        for bytes in [
            b"HTTP/1.1 301 Redirect\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabc",
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\nabc",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffff\r\na",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n0\r\n\r\n",
        ] {
            let mut buf = [0; 256];
            buf[..bytes.len()].copy_from_slice(bytes);
            assert!(http_body(&mut buf[..bytes.len()]).is_err());
        }
    }
}
