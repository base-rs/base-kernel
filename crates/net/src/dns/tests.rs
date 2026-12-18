// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use alloc::vec;

const ID: u16 = 0x1234;

/// An answer to the query for `name`'s addresses of `kind`, built a record at a time.
struct Answer {
    header: [u8; HEADER_LENGTH],
    body: Vec<u8>,
}

impl Answer {
    /// An answer with response code `code`, its question for `name` and `kind`.
    fn new(name: &str, kind: u16, code: u8) -> Self {
        let mut header = [0; HEADER_LENGTH];
        header[..2].copy_from_slice(&ID.to_be_bytes());
        header[2] = 0x81;
        header[3] = 0x80 | code;
        header[5] = 1;
        let mut body = Vec::new();
        encode_name(name, &mut body).unwrap();
        body.extend_from_slice(&kind.to_be_bytes());
        body.extend_from_slice(&CLASS_IN.to_be_bytes());
        Self { header, body }
    }

    /// Add a record, to the answer section, or the authority section if `authority`, with its owner as raw bytes.
    fn record_raw(
        mut self,
        owner: &[u8],
        kind: u16,
        ttl: u32,
        data: &[u8],
        authority: bool,
    ) -> Self {
        self.body.extend_from_slice(owner);
        self.body.extend_from_slice(&kind.to_be_bytes());
        self.body.extend_from_slice(&CLASS_IN.to_be_bytes());
        self.body.extend_from_slice(&ttl.to_be_bytes());
        self.body
            .extend_from_slice(&(data.len() as u16).to_be_bytes());
        self.body.extend_from_slice(data);
        let index = if authority { 9 } else { 7 };
        self.header[index] += 1;
        self
    }

    fn record(self, owner: &str, kind: u16, ttl: u32, data: &[u8]) -> Self {
        let mut encoded = Vec::new();
        encode_name(owner, &mut encoded).unwrap();
        self.record_raw(&encoded, kind, ttl, data, false)
    }

    /// Add the zone's SOA record to the authority section, with `minimum`.
    fn soa(self, ttl: u32, minimum: u32) -> Self {
        let mut data = Vec::new();
        encode_name("ns.example", &mut data).unwrap();
        encode_name("admin.example", &mut data).unwrap();
        for field in [1, 7200, 3600, 1_209_600, minimum] {
            data.extend_from_slice(&u32::to_be_bytes(field));
        }
        let mut owner = Vec::new();
        encode_name("example", &mut owner).unwrap();
        self.record_raw(&owner, TYPE_SOA, ttl, &data, true)
    }

    fn bytes(&self) -> Vec<u8> {
        let mut message = self.header.to_vec();
        message.extend_from_slice(&self.body);
        message
    }
}

fn encoded(name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    encode_name(name, &mut out).unwrap();
    out
}

#[test]
fn writes_queries() {
    let message = query(ID, "www.Example.com.", TYPE_AAAA).unwrap();
    assert_eq!(&message[..2], &ID.to_be_bytes());
    assert_eq!(&message[2..12], &[0x01, 0, 0, 1, 0, 0, 0, 0, 0, 1]);
    let (name, offset) = read_name(&message, HEADER_LENGTH).unwrap();
    assert_eq!(name, b"www.example.com");
    assert_eq!(u16_at(&message, offset), Some(TYPE_AAAA));
    assert_eq!(u16_at(&message, offset + 2), Some(CLASS_IN));
    // EDNS0: the root, OPT, and the payload offered.
    let opt = &message[offset + 4..];
    assert_eq!(opt, &[0, 0, 41, 0x04, 0xD0, 0, 0, 0, 0, 0, 0]);
    // Names that cannot be: empty labels, a label too long, or a name too long.
    assert_eq!(query(ID, "", TYPE_A), None);
    assert_eq!(query(ID, "a..b", TYPE_A), None);
    assert_eq!(query(ID, &"x".repeat(64), TYPE_A), None);
    assert!(query(ID, &"x".repeat(63), TYPE_A).is_some());
    let long = [&"x".repeat(63); 4].map(|label| label.as_str()).join(".");
    assert_eq!(query(ID, &long, TYPE_A), None, "{} bytes", long.len());
    assert!(query(ID, &long[..250], TYPE_A).is_some());
}

#[test]
fn reads_addresses() {
    let message = Answer::new("example.com", TYPE_A, 0)
        .record("Example.COM", TYPE_A, 300, &[192, 0, 2, 1])
        .record("example.com", TYPE_A, 60, &[192, 0, 2, 2])
        // Of another name, or kind, or the wrong length: ignored.
        .record("other.com", TYPE_A, 60, &[192, 0, 2, 3])
        .record("example.com", TYPE_AAAA, 60, &[0; 16])
        .record("example.com", TYPE_A, 60, &[192, 0, 2])
        .bytes();
    assert_eq!(
        parse(&message, ID, "EXAMPLE.com.", TYPE_A),
        Some(Outcome::Addresses(vec![
            (IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 300),
            (IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2)), 60),
        ]))
    );
    let six = Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1);
    let message = Answer::new("example.com", TYPE_AAAA, 0)
        .record("example.com", TYPE_AAAA, 120, &six.octets())
        .bytes();
    assert_eq!(
        parse(&message, ID, "example.com", TYPE_AAAA),
        Some(Outcome::Addresses(vec![(IpAddr::V6(six), 120)]))
    );
}

#[test]
fn follows_aliases() {
    let message = Answer::new("www.example.com", TYPE_A, 0)
        .record(
            "www.example.com",
            TYPE_CNAME,
            300,
            &encoded("edge.example.net"),
        )
        .record(
            "edge.example.net",
            TYPE_CNAME,
            300,
            &encoded("host.example.net"),
        )
        .record("host.example.net", TYPE_A, 30, &[198, 51, 100, 7])
        // The alias's own name has no addresses of its own.
        .record("www.example.com", TYPE_A, 30, &[198, 51, 100, 8])
        .bytes();
    assert_eq!(
        parse(&message, ID, "www.example.com", TYPE_A),
        Some(Outcome::Addresses(vec![(
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7)),
            30
        )]))
    );
    // A chain that ends without addresses, or loops: no data.
    let unfinished = Answer::new("a.example", TYPE_A, 0)
        .record("a.example", TYPE_CNAME, 300, &encoded("b.example"))
        .bytes();
    assert_eq!(
        parse(&unfinished, ID, "a.example", TYPE_A),
        Some(Outcome::NoData(None))
    );
    let looping = Answer::new("a.example", TYPE_A, 0)
        .record("a.example", TYPE_CNAME, 300, &encoded("b.example"))
        .record("b.example", TYPE_CNAME, 300, &encoded("a.example"))
        .bytes();
    assert_eq!(
        parse(&looping, ID, "a.example", TYPE_A),
        Some(Outcome::NoData(None))
    );
    // An alias whose target is malformed ends the chain there.
    let mut malformed = Answer::new("a.example", TYPE_A, 0)
        .record("a.example", TYPE_CNAME, 300, &[0x40])
        .record("a.example", TYPE_A, 30, &[192, 0, 2, 9])
        .bytes();
    assert_eq!(
        parse(&malformed, ID, "a.example", TYPE_A),
        Some(Outcome::Addresses(vec![(
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9)),
            30
        )]))
    );
    malformed.truncate(malformed.len() - 1);
    assert_eq!(
        parse(&malformed, ID, "a.example", TYPE_A),
        None,
        "cut short"
    );
}

#[test]
fn reads_negative_answers() {
    let missing = Answer::new("nowhere.example", TYPE_A, NAME_ERROR)
        .soa(3600, 300)
        .bytes();
    assert_eq!(
        parse(&missing, ID, "nowhere.example", TYPE_A),
        Some(Outcome::NoSuchName(Some(300)))
    );
    let empty = Answer::new("v4.example", TYPE_AAAA, 0).soa(60, 300).bytes();
    assert_eq!(
        parse(&empty, ID, "v4.example", TYPE_AAAA),
        Some(Outcome::NoData(Some(60))),
        "the lesser of the record's time to live and the minimum"
    );
    assert_eq!(
        parse(
            &Answer::new("x.example", TYPE_A, NAME_ERROR).bytes(),
            ID,
            "x.example",
            TYPE_A
        ),
        Some(Outcome::NoSuchName(None))
    );
    // A malformed SOA record gives no time; other authority records are passed over.
    let mut bad = Answer::new("x.example", TYPE_A, NAME_ERROR);
    bad = bad.record_raw(&encoded("example"), TYPE_SOA, 60, &[0, 0, 1, 2, 3], true);
    bad = bad.record_raw(&encoded("example"), 2, 60, &encoded("ns.example"), true);
    assert_eq!(
        parse(&bad.bytes(), ID, "x.example", TYPE_A),
        Some(Outcome::NoSuchName(None))
    );
    let mut short = Vec::new();
    short.extend_from_slice(&encoded("ns.example"));
    short.extend_from_slice(&encoded("admin.example"));
    short.extend_from_slice(&[0; 16]);
    let short = Answer::new("x.example", TYPE_A, NAME_ERROR)
        .record_raw(&encoded("example"), TYPE_SOA, 60, &short, true)
        .record_raw(&encoded("example"), 2, 60, &[0; 4], true);
    assert_eq!(
        parse(&short.bytes(), ID, "x.example", TYPE_A),
        Some(Outcome::NoSuchName(None)),
        "a minimum beyond the record"
    );
    // Failures, and truncation.
    let failed = Answer::new("x.example", TYPE_A, 2).bytes();
    assert_eq!(
        parse(&failed, ID, "x.example", TYPE_A),
        Some(Outcome::Failure(2))
    );
    let mut truncated = Answer::new("x.example", TYPE_A, 0);
    truncated.header[2] |= 0x02;
    assert_eq!(
        parse(&truncated.bytes(), ID, "x.example", TYPE_A),
        Some(Outcome::Truncated)
    );
}

#[test]
fn takes_only_answers_to_the_query() {
    let answer = Answer::new("example.com", TYPE_A, 0).bytes();
    assert!(parse(&answer, ID, "example.com", TYPE_A).is_some());
    // Another ID, name, kind or class; a query rather than a response; another opcode; more questions; or too short.
    assert_eq!(parse(&answer, ID + 1, "example.com", TYPE_A), None);
    assert_eq!(parse(&answer, ID, "example.org", TYPE_A), None);
    assert_eq!(parse(&answer, ID, "example.com", TYPE_AAAA), None);
    let mut other = answer.clone();
    let class = other.len() - 1;
    other[class] = 3;
    assert_eq!(parse(&other, ID, "example.com", TYPE_A), None);
    let mut asking = answer.clone();
    asking[2] &= 0x7F;
    assert_eq!(parse(&asking, ID, "example.com", TYPE_A), None);
    let mut opcode = answer.clone();
    opcode[2] |= 0x10;
    assert_eq!(parse(&opcode, ID, "example.com", TYPE_A), None);
    let mut questions = answer.clone();
    questions[5] = 2;
    assert_eq!(parse(&questions, ID, "example.com", TYPE_A), None);
    assert_eq!(parse(&answer[..11], ID, "example.com", TYPE_A), None);
    assert_eq!(
        parse(&answer[..answer.len() - 2], ID, "example.com", TYPE_A),
        None
    );
    assert_eq!(
        parse(&answer[..15], ID, "example.com", TYPE_A),
        None,
        "a cut name"
    );
    // Records counted but missing.
    let mut missing = answer.clone();
    missing[7] = 1;
    assert_eq!(parse(&missing, ID, "example.com", TYPE_A), None);
    let mut missing = answer;
    missing[9] = 1;
    assert_eq!(parse(&missing, ID, "example.com", TYPE_A), None);
}

#[test]
fn refuses_answers_cut_short() {
    let six = Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1);
    let whole = Answer::new("example.com", TYPE_AAAA, 0)
        .record("example.com", TYPE_AAAA, 60, &six.octets())
        .bytes();
    assert!(parse(&whole, ID, "example.com", TYPE_AAAA).is_some());
    // Cut anywhere, in the question or the record: refused.
    for length in 0..whole.len() {
        assert_eq!(
            parse(&whole[..length], ID, "example.com", TYPE_AAAA),
            None,
            "{length}"
        );
    }
    // An address of the wrong length is no address.
    let wrong = Answer::new("example.com", TYPE_AAAA, 0)
        .record("example.com", TYPE_AAAA, 60, &six.octets()[..15])
        .bytes();
    assert_eq!(
        parse(&wrong, ID, "example.com", TYPE_AAAA),
        Some(Outcome::NoData(None))
    );
    // An SOA record at the end of the message whose data is cut, before either name ends or in its fields: no time.
    let mut names = encoded("ns.example");
    names.extend_from_slice(&encoded("admin.example"));
    for data in [
        &[][..],
        &encoded("ns.example"),
        &names,
        &[names.as_slice(), &[0; 12]].concat(),
    ] {
        let message = Answer::new("x.example", TYPE_A, NAME_ERROR)
            .record_raw(&encoded("example"), TYPE_SOA, 60, data, true)
            .bytes();
        assert_eq!(
            parse(&message, ID, "x.example", TYPE_A),
            Some(Outcome::NoSuchName(None)),
            "{} bytes",
            data.len()
        );
    }
}

#[test]
fn reads_compressed_names_within_bounds() {
    // The answer's owner points back at the question's name.
    let message = Answer::new("example.com", TYPE_A, 0)
        .record_raw(&[0xC0, 12], TYPE_A, 60, &[192, 0, 2, 1], false)
        .bytes();
    assert_eq!(
        parse(&message, ID, "example.com", TYPE_A),
        Some(Outcome::Addresses(vec![(
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)),
            60
        )]))
    );
    // A label, then a pointer.
    let mut message = vec![0; 12];
    message.extend_from_slice(&encoded("example.com"));
    let at = message.len();
    message.extend_from_slice(&[3, b'w', b'w', b'w', 0xC0, 12]);
    assert_eq!(
        read_name(&message, at),
        Some((b"www.example.com".to_vec(), at + 6))
    );
    // A pointer to itself loops, and is cut off; so is a pointer beyond the message, or half of one.
    assert_eq!(read_name(&[0xC0, 0], 0), None);
    assert_eq!(read_name(&[0xC0, 9], 0), None);
    assert_eq!(read_name(&[0xC0], 0), None);
    // Extended label types, and labels beyond the message.
    assert_eq!(read_name(&[0x40, 0], 0), None);
    assert_eq!(read_name(&[0x80, 0], 0), None);
    assert_eq!(read_name(&[5, b'a', 0], 0), None);
    // A name longer than 255 bytes, which pointers could otherwise build.
    let mut long = Vec::new();
    for _ in 0..4 {
        long.push(63);
        long.extend_from_slice(&[b'x'; 63]);
    }
    long.push(0);
    assert_eq!(read_name(&long, 0), None);
    assert_eq!(normalize("A.B."), b"a.b");
}
