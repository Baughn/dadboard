/// Conservative BankID / 2FA / login OTP filter for ingested SMS messages.
///
/// Drops sensitive authentication codes before SQLite storage so one-time
/// passwords never enter the database or AI triage context, while preserving
/// normal Norwegian texts such as BankID login notices ("Logg inn med BankID"),
/// parcel pickup codes (`hentekode`), flight booking references (`referansekode`),
/// and appointment reminders.
///
/// Note: No heuristic filter is 100% airtight — some non-standard codes may still
/// pass through, and a few harmless texts like "Kode til døra: 4829" will be
/// dropped (failing on the safer side).
pub fn looks_like_otp(_sender: &str, text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }

    // 1. Bare code-only SMS: 4-8 digits with optional spaces/dashes and no letters.
    if is_bare_numeric_code(trimmed) {
        return true;
    }

    let lower = trimmed.to_lowercase();

    // 2. Google verification code format: `G-123456`
    if has_google_otp_token(&lower) {
        return true;
    }

    // 3. Require a code-like numeric token (4-8 digits, or split 3+3 / 4+4 with space/dash).
    // Without one, keep the message regardless of words (preserves "Logg inn med BankID" notices).
    if !has_code_token(&lower) {
        return false;
    }

    // 4. Explicit Norwegian & English auth/OTP phrases (paired with a code token above).
    // Plain "bankid" is intentionally excluded so login-notice SMS that also contain a year
    // or phone number are NOT dropped.
    const EXPLICIT_OTP_PHRASES: &[&str] = &[
        "engangskode",
        "engangs-kode",
        "engangs kode",
        "engangspassord",
        "engangs-passord",
        "engangs passord",
        "verifiseringskode",
        "bekreftelseskode",
        "sikkerhetskode",
        "påloggingskode",
        "innloggingskode",
        "autentiseringskode",
        "godkjenningskode",
        "verification code",
        "security code",
        "login code",
        "log-in code",
        "sign-in code",
        "signin code",
        "one-time password",
        "one-time code",
        "one time password",
        "one time code",
        "auth code",
        "authentication code",
        "passcode",
        "ikke del denne koden",
        "del aldri denne koden",
        "del aldri koden",
        "never share this code",
        "do not share this code",
        "apple-id-kode",
        "apple account code",
        "apple id code",
    ];
    if EXPLICIT_OTP_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }

    // 5. General code/password words as standalone words (paired with a code token above).
    // Compound words like "hentekode" or "referansekode" remain single tokens and still pass.
    const CODE_WORDS: &[&str] = &[
        "kode", "koden", "code", "passord", "password", "pin", "otp", "2fa", "totp",
    ];
    if CODE_WORDS.iter().any(|w| has_standalone_word(&lower, w)) {
        return true;
    }

    false
}

fn is_bare_numeric_code(s: &str) -> bool {
    let mut digits = 0usize;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            digits += 1;
        } else if ch == ' ' || ch == '-' {
            continue;
        } else {
            return false;
        }
    }
    (4..=8).contains(&digits)
}

fn has_google_otp_token(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'g'
            && i + 7 < bytes.len()
            && bytes[i + 1] == b'-'
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && bytes[i + 2..i + 8].iter().all(|b| b.is_ascii_digit())
            && (i + 8 == bytes.len() || !bytes[i + 8].is_ascii_alphanumeric())
        {
            return true;
        }
    }
    false
}

/// Returns true if `s` contains either:
/// - a standalone 4-8 ASCII digit token (e.g., `4829`, `482910`), or
/// - a split 6- or 8-digit code formatted as `NNN-NNN`, `NNN NNN`, `NNNN-NNNN`, or `NNNN NNNN`.
fn has_code_token(s: &str) -> bool {
    if s.split(|c: char| !c.is_alphanumeric())
        .any(|tok| (4..=8).contains(&tok.len()) && tok.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    let bytes = s.as_bytes();
    for group in [3usize, 4usize] {
        let total = group * 2 + 1;
        if bytes.len() < total {
            continue;
        }
        for i in 0..=bytes.len() - total {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let after_ok = i + total == bytes.len() || !bytes[i + total].is_ascii_alphanumeric();
            let sep = bytes[i + group];
            if before_ok
                && after_ok
                && (sep == b'-' || sep == b' ')
                && bytes[i..i + group].iter().all(|b| b.is_ascii_digit())
                && bytes[i + group + 1..i + total]
                    .iter()
                    .all(|b| b.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

fn has_standalone_word(s: &str, word: &str) -> bool {
    s.split(|c: char| !c.is_alphanumeric())
        .any(|tok| tok == word)
}

/// Builds a concise single-line preview summary for an ingested SMS.
pub fn sms_summary(sender: &str, text: &str) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let preview: String = collapsed.chars().take(160).collect();
    if collapsed.chars().count() > 160 {
        format!("SMS fra {sender} — {preview}…")
    } else {
        format!("SMS fra {sender} — {preview}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_norwegian_and_english_otps() {
        let cases = [
            ("Avsender", "Din kode er 482910"),
            ("Avsender", "Your code is 482910"),
            ("Avsender", "Engangspassord: 482910"),
            ("Avsender", "Ditt engangspassord er 482910"),
            ("Avsender", "Bruk kode 482910 for å logge inn"),
            ("Avsender", "123456 is your Facebook code"),
            ("Avsender", "Your WhatsApp code: 482-910"),
            ("Avsender", "Your WhatsApp code: 482 910"),
            ("Avsender", "Vipps: Koden din er 4829"),
            ("Avsender", "Kode: 482910. Gyldig i 10 minutter."),
            ("BankID", "Din engangskode er 482910. Ikke del koden."),
            ("BankID", "Din BankID-kode er 482910"),
            ("Google", "G-918273 er Google-bekreftelseskoden din."),
            ("Apple", "Your Apple Account Code is: 554120. Do not share it."),
            ("MinID", "Din kode for innlogging i ID-porten er 83921."),
            ("+4790000000", "482910"),
            ("+4790000000", "482 910"),
            ("Auth", "Your one-time password (OTP) is 123456"),
            ("DNB", "Din sikkerhetskode er 7742. Del aldri denne koden."),
        ];
        for (sender, text) in cases {
            assert!(
                looks_like_otp(sender, text),
                "expected OTP to be dropped: sender={sender:?} text={text:?}"
            );
        }
    }

    #[test]
    fn preserves_normal_norwegian_sms_including_bankid_notices_and_parcel_codes() {
        let cases = [
            (
                "Helsenorge",
                "Du har fått ny melding fra legen. Logg inn med BankID på helsenorge.no for å lese den.",
            ),
            (
                "Digipost",
                "Du har mottatt et brev i Digipost. Logg inn med BankID.",
            ),
            (
                "Helsenorge",
                "Du har fått ny melding fra legen. Logg inn med BankID på helsenorge.no innen 2027. Ring 22001234 ved spørsmål.",
            ),
            ("Posten", "Pakken din er klar. Hentekode: 4829."),
            (
                "Posten",
                "Pakken din er klar til henting på Coop Extra. Hentekode: 4829.",
            ),
            (
                "PostNord",
                "Du har en pakke å hente. Hentekode 839201, åpent til 21:00.",
            ),
            (
                "Norwegian",
                "Påminnelse: Fly DY123 til Bergen 6. jan kl 15:05. Referansekode: ABC123.",
            ),
            (
                "Sentrum legesenter",
                "Påminnelse: Time tirsdag 12.01 kl 10:30. Ring 22001234 ved endring.",
            ),
            ("+4790012345", "Hei! Bussen kommer kl 14:15."),
        ];
        for (sender, text) in cases {
            assert!(
                !looks_like_otp(sender, text),
                "expected normal SMS to be kept: sender={sender:?} text={text:?}"
            );
        }
    }
}
