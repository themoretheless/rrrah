# Copyright Enforcement Frameworks Reference

This document provides authoritative reference information on copyright enforcement frameworks used by the dmca-takedown-assistant skill.

## DMCA (United States) - 17 U.S.C. § 512

### Safe Harbor Provisions

The Digital Millennium Copyright Act (DMCA) provides safe harbor for service providers who comply with notice-and-takedown requirements.

#### Notice-and-Takedown Requirements (17 U.S.C. § 512(c)(3)(A))

A proper takedown notice MUST include:

1. **Physical or electronic signature** of the copyright owner or authorized agent
2. **Identification of the copyrighted work** claimed to have been infringed
3. **Identification of the infringing material** and its location
4. **Contact information** for the copyright owner (address, phone, email)
5. **Good faith belief** statement that use of the material is unauthorized
6. **Statement under penalty of perjury** that the information is accurate and the notifier is authorized

#### Counter-Notice Process

If a user believes material was removed by mistake or misidentification, they may send a counter-notice including:

1. Physical or electronic signature
2. Identification of removed material and its location before removal
3. Statement under penalty of perjury that material was removed by mistake or misidentification
4. Consent to jurisdiction of the federal district court for the district where the address is located

**Timeline**: Service provider must notify copyright owner within 10-14 days of counter-notice. If copyright owner does not file suit within 10-14 days, material may be restored.

### Designated Agent Directory

Service providers must maintain a designated agent for copyright notifications and register with the US Copyright Office.

**Current Registry**: https://www.copyright.gov/dmca-directory/

## EU DSM Directive - Article 17

### Framework

The Directive on Copyright in the Digital Single Market (DSM Directive) Article 17 (formerly Article 13) establishes that:

- Online content-sharing service providers are liable for unauthorized uploads
- Providers must seek authorization from rightsholders
- Providers must ensure no unauthorized content is available
- Providers must use effective content recognition tools

### Notice Process

EU Member States implement Article 17 differently. Key requirements:

1. **Rightsholder authorization** sought first
2. **Content ID systems** for detection
3. **Notice-and-action** procedures (similar to DMCA but with variations)
4. **User-generated content** exceptions

### Jurisdiction-Specific Implementation

- **Germany**: Urheberrechtsgesetz (UrhG) + DSM-Umsetzungsgesetz
- **France**: Code de la propriété intellectuelle + DSM Directive
- **UK**: Copyright, Designs and Patents Act 1988 s.97A + Online Safety Act 2023

## Berne Convention

### International Framework

The Berne Convention for the Protection of Literary and Artistic Works establishes minimum copyright protection standards across signatory countries.

### Key Provisions

1. **Automatic protection**: No registration required
2. **Minimum term**: Life of author + 50 years (most countries extend to +70)
3. **National treatment**: Foreign authors receive same protection as nationals
4. **Moral rights**: Right of attribution and integrity

### Relevance to Takedown

For jurisdictions without specific DMCA-style laws, Berne Convention provides the baseline for copyright protection. Enforcement procedures vary by national implementation.

## Platform-Specific Procedures

### YouTube (Google LLC)

- **Form**: https://support.google.com/legal/troubleshooter/1114105
- **Email**: copyright@youtube.com
- **Process**: Web form or email, automated Content ID matching
- **Timeline**: Typically 24-48 hours for review

### Facebook/Meta

- **Email**: ip@fb.com (Facebook), ip@instagram.com (Instagram)
- **Form**: https://www.facebook.com/help/contact/208325323120823
- **Process**: IP Help Center form
- **Timeline**: Typically 24-48 hours

### X (Twitter)

- **Email**: copyright@x.com
- **Form**: https://help.x.com/forms/dmca
- **Process**: DMCA form submission
- **Timeline**: Typically 24-48 hours

### GitHub

- **Form**: https://github.com/contact/dmca
- **Process**: DMCA contact form
- **Repository**: Public repository of DMCA notices: https://github.com/github/dmca

## Evidence Chain Standards

### Chain of Custody

For court-defensible evidence, maintain:

1. **Timestamp**: Capture date/time of evidence collection
2. **Source**: Document where evidence was obtained
3. **Integrity**: Hash (SHA-256) of content for tamper evidence
4. **Sequence**: Link each evidence item to previous with HMAC
5. **Attestation**: Document who collected evidence and methodology

### Best Practices

- **Automated collection**: Use tools to prevent human error
- **Immutable storage**: Store evidence in write-once systems
- **Audit trail**: Log all access to evidence
- **Backup**: Maintain copies in secure locations

## Jurisdiction Classification Logic

### ccTLD Resolution

Primary mapping of country-code TLDs to jurisdictions:

| ccTLD | Jurisdiction | Legal Framework |
|-------|-------------|-----------------|
| .us | US | DMCA 17 USC 512 |
| .eu | EU | DSM Directive |
| .uk | UK | CDPA 1988 s.97A |
| .de | DE | UrhG + DSM-Umsetzungsgesetz |
| .fr | FR | Code de la propriété intellectuelle |
| .jp | JP | Copyright Act + Provider Liability Limitation |
| .vn | VN | Civil Code 2015 + Law on IP |
| .br | BR | Lei de Direitos Autorais + Marco Civil |
| .ca | CA | Copyright Act Notice-and-Notice |
| .au | AU | Copyright Act + Online Infringement Scheme |

### Fallback Hierarchy

1. **WHOIS country**: Registrant country from WHOIS database
2. **ccTLD mapping**: Country code from domain
3. **Physical location**: Server location if known
4. **Berne Convention**: Default for unrecognized jurisdictions

## Perceptual Hashing Methods

### pHash (Perceptual Hash)

- **Algorithm**: DCT-based perceptual hashing
- **Output**: 64-bit hash
- **Matching**: Hamming distance ≤8 bits (87.5% similarity)
- **Use**: General image similarity detection

### dHash (Difference Hash)

- **Algorithm**: Gradient-based hashing
- **Output**: 64-bit hash
- **Matching**: Hamming distance ≤10 bits (84.4% similarity)
- **Use**: Robust to color changes

### aHash (Average Hash)

- **Algorithm**: Mean-based hashing
- **Output**: 64-bit hash
- **Matching**: Hamming distance ≤12 bits (81.3% similarity)
- **Use**: Fast approximate matching

### SHA-256 (Exact Match)

- **Algorithm**: Cryptographic hash
- **Output**: 256-bit hash
- **Matching**: Exact equality required
- **Use**: Bit-for-bit identical file detection

### Confidence Scoring

```python
confidence_pct = (64 - hamming_distance) / 64 * 100
```

- **≥85%**: High confidence (Takedown Ready)
- **70-84%**: Medium confidence (Additional evidence needed)
- **<70%**: Low confidence (Insufficient Evidence)

## Quality Standards

### Evidence Hierarchy

| Tier | Type | Examples |
|------|------|----------|
| Tier 1 | Systematic review/meta-analysis, official standards | WIPO reports, US Copyright Office publications |
| Tier 2 | Peer-reviewed papers, RCTs | Academic journals, law reviews |
| Tier 3 | Industry reports, professional guidelines | Lumen Database, platform transparency reports |
| Tier 4 | News, blogs, vendor documentation | Tech news, company blogs |

### Minimum Evidence Requirements

- **≥3 sources** per analysis
- **≥1 Tier 1 or Tier 2** source
- **All sources cited** with tier labels
- **Recent sources** (within 2 years) unless historical context required

## Reference Resources

### Authoritative Sources

- **WIPO**: https://www.wipo.int/ - World Intellectual Property Organization
- **US Copyright Office**: https://www.copyright.gov/ - United States copyright authority
- **EU Copyright**: https://digital-strategy.ec.europa.eu/en/policies/copyright - EU copyright policy
- **Lumen Database**: https://lumendatabase.org/ - Takedown notice archive
- **Chilling Effects**: https://www.lumendatabase.org/ (formerly) - Legal threats archive

### Academic Resources

- **Journal of Intellectual Property Law** (Oxford)
- **International Journal of Law and Information Technology** (Springer)
- **Computer Law and Security Review** (Elsevier)
- **Berkeley Technology Law Journal**
- **Stanford Technology Law Review**

### Platform Resources

- **Google Transparency**: https://transparencyreport.google.com/copyright
- **Facebook IP Policy**: https://www.facebook.com/help/ip
- **Twitter IP Policy**: https://help.twitter.com/rules-and-policies/copyright-policy
- **GitHub DMCA Guide**: https://docs.github.com/articles/guide-to-submitting-a-dmca-takedown-notice

---

**Last Updated**: 2026-07-20
**Version**: 1.1.0
