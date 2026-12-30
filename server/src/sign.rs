//! AWS Signature Version 4: how requests to R2 show who sends them.

use std::collections::BTreeMap;

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

/// By name in small letters. `host` belongs in it.
pub type Headers = BTreeMap<String, String>;

pub struct Keys {
    pub id: String,
    pub secret: String,
    pub region: String,
}

/// What is signed: the path is encoded for an address already, and has no query of its own.
pub struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub headers: &'a Headers,
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn mac(key: &[u8]) -> Hmac<Sha256> {
    Hmac::new_from_slice(key).expect("a key of any length will do")
}

fn hmac(key: &[u8], text: &str) -> [u8; 32] {
    let mut mac = mac(key);
    mac.update(text.as_bytes());
    mac.finalize().into_bytes().into()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Seconds since 1970 as `20130524T000000Z`.
pub fn stamp(now: u64) -> String {
    let (mut days, rest) = (now / 86_400, now % 86_400);
    let leap = |y: u64| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let mut year = 1970;
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let mut month = 1;
    for length in [
        31,
        28 + u64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    let (h, m, s) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{year:04}{month:02}{:02}T{h:02}{m:02}{s:02}Z", days + 1)
}

fn encode(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    text.bytes()
        .map(|b| {
            if plain(b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

impl Keys {
    fn scope(&self, time: &str) -> String {
        format!("{}/{}/s3/aws4_request", &time[..8], self.region)
    }

    fn signature(&self, time: &str, request: &Request, query: &str, payload: &str) -> String {
        let headers: String = request
            .headers
            .iter()
            .map(|(name, value)| format!("{name}:{}\n", value.trim()))
            .collect();
        let canonical = [
            request.method,
            request.path,
            query,
            &headers,
            &signed(request.headers),
            payload,
        ]
        .join("\n");
        let scope = self.scope(time);
        let digest = hex(&sha256(canonical.as_bytes()));
        let text = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{digest}");
        let start = hmac(format!("AWS4{}", self.secret).as_bytes(), &time[..8]);
        let key = [&self.region, "s3", "aws4_request"]
            .iter()
            .fold(start, |key, part| hmac(&key, part));
        hex(&hmac(&key, &text))
    }

    /// The `Authorization` of a request. `x-amz-date` and `x-amz-content-sha256` must be among its headers.
    pub fn authorization(&self, time: &str, request: &Request, payload: &str) -> String {
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{},SignedHeaders={},Signature={}",
            self.id,
            self.scope(time),
            signed(request.headers),
            self.signature(time, request, "", payload)
        )
    }

    /// The query of an address that works for `seconds` for whoever has it, with exactly these headers.
    pub fn presign(&self, time: &str, request: &Request, seconds: u64) -> String {
        let query = format!(
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={time}&X-Amz-Expires={seconds}&X-Amz-SignedHeaders={}",
            encode(&format!("{}/{}", self.id, self.scope(time))),
            encode(&signed(request.headers)),
        );
        let signature = self.signature(time, request, &query, "UNSIGNED-PAYLOAD");
        format!("{query}&X-Amz-Signature={signature}")
    }
}

fn signed(headers: &Headers) -> String {
    headers
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keys, bucket and moment of the examples in the documentation of S3.
    fn example() -> Keys {
        Keys {
            id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            region: "us-east-1".into(),
        }
    }

    const MOMENT: &str = "20130524T000000Z";

    fn headers(list: &[(&str, &str)]) -> Headers {
        let own = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
        list.iter().map(own).collect()
    }

    #[test]
    fn times_are_written_as_amazon_wants_them() {
        for (seconds, text) in [
            (0, "19700101T000000Z"),
            (951_782_399, "20000228T235959Z"),
            (951_782_400, "20000229T000000Z"),
            (1_369_353_600, MOMENT),
            (1_735_689_599, "20241231T235959Z"),
            (4_107_542_400, "21000301T000000Z"),
        ] {
            assert_eq!(stamp(seconds), text);
        }
    }

    #[test]
    fn presigned_address_of_the_documentation() {
        let request = Request {
            method: "GET",
            path: "/test.txt",
            headers: &headers(&[("host", "examplebucket.s3.amazonaws.com")]),
        };
        let query = example().presign(MOMENT, &request, 86400);
        assert_eq!(
            query,
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request\
             &X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host\
             &X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }

    #[test]
    fn signed_headers_of_the_documentation() {
        let nothing = hex(&sha256(b""));
        let get = Request {
            method: "GET",
            path: "/test.txt",
            headers: &headers(&[
                ("host", "examplebucket.s3.amazonaws.com"),
                ("range", "bytes=0-9"),
                ("x-amz-content-sha256", &nothing),
                ("x-amz-date", MOMENT),
            ]),
        };
        assert_eq!(
            example().authorization(MOMENT, &get, &nothing),
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );

        let content = hex(&sha256(b"Welcome to Amazon S3."));
        let put = Request {
            method: "PUT",
            path: "/test%24file.text",
            headers: &headers(&[
                ("date", "Fri, 24 May 2013 00:00:00 GMT"),
                ("host", "examplebucket.s3.amazonaws.com"),
                ("x-amz-content-sha256", &content),
                ("x-amz-date", MOMENT),
                ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ]),
        };
        let answer = example().authorization(MOMENT, &put, &content);
        assert!(
            answer.ends_with("98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"),
            "{answer}"
        );
    }
}
