# SECOND-KNOWLEDGE-BRAIN.md - Skill 172: dmca-takedown-assistant

> **Living Knowledge Base** - updated by `tools/knowledge_updater.py` on a weekly
> schedule. All entries date-stamped; new entries appended at the bottom.
> Evidence hierarchy: Systematic Review > Meta-Analysis > Guideline/RCT >
> Cohort > Expert Consensus > News.

---

## 1. Core Concepts and Frameworks

### 1.1 Copyright law (foundational)
- **Berne Convention (1886, Paris Act 1971)**: automatic protection; no
  registration required for nationals of member states; minimum term life +
  50 years (most states extend to life + 70). WIPO administers the treaty.
- **WIPO Copyright Treaty (WCT, 1996)** and **WIPO Performances and
  Phonograms Treaty (WPPT, 1996)**: digital-era rights acknowledged by DMCA
  and EU InfoSoc Directive.
- **DMCA 17 USC 512 (US)**: safe-harbor notice-and-takedown regime for
  online service providers. Compliant notice triggers immunity; 512(c)
  covers storage, 512(d) covers linking. Good-faith statement + perjury
  clause required.
- **EU DSM Directive (EU) 2019/790 Art. 17**: replaces mere notice-and-takedown
  with licensing + best-effort upload filtering for OCSSPs; layered notice
  and redress mechanism. E-Commerce Directive 2000/31/EC Art. 14-15 still
  applies to other intermediaries.
- **National laws vary**: UK CDPA 1988 s.97A; Germany UrhG + DSM-Umsetzungsgesetz;
  France CPI + DSM; Japan Copyright Act + Provider Liability Limitation Act;
  Vietnam IP Law (amended 2022) + Decree 17/2023/ND-CP; Brazil Lei 9.610/1998
  + Marco Civil (Lei 12.965/2014); Canada CDPA s.41.25 notice-and-notice;
  Australia Copyright Act 1968.

### 1.2 Takedown notice elements (17 USC 512(c)(3)(A))
1. Physical or electronic signature of the owner/authorized person.
2. Identification of the copyrighted work claimed to have been infringed.
3. Identification of the infringing material to be removed (URL/location).
4. Contact information of the complaining party (address, phone, email).
5. Good-faith belief statement that the use is unauthorized.
6. Accuracy statement under penalty of perjury + authority to act.

A materially misrepresenting notice exposes the sender to 512(f) liability.

### 1.3 Detection methods
- **Perceptual hashing**: pHash (DCT-based), dHash (gradient), aHash (average).
  Robust to compression, scaling, mild cropping; 64-bit hashes compared by
  Hamming distance. Threshold tuning balances false positives vs false
  negatives (see `DetectionThresholds` in `config/dmca_config.py`).
- **Cryptographic hashing**: SHA-256 for byte-identical exact copies.
- **Watermarking**: visible/invisible embedding for ownership evidence.
- **Content ID / fingerprint registries**: platform-scale reference databases
  (YouTube Content ID, Facebook Rights Manager).
- **Video**: per-keyframe perceptual hashing + temporal alignment.

### 1.4 Process (notice-and-takedown)
Send -> platform removes -> counter-notice (typically 10-14 days) -> putback
unless court action -> court action. Cross-border: determine host/jurisdiction
first (US 512 vs EU DSM Art. 17 vs national). Lumen Database archives notices
for transparency. Counter-notice windows and putback windows are per-
jurisdiction (see `JURISDICTIONS` in `config/dmca_config.py`).

### 1.5 Cross-border jurisdiction and safe harbor
Determine the registrable domain, WHOIS country, and hosting country. WHOIS
country takes precedence over ccTLD guess; unknown jurisdictions default to
Berne Convention + national law (limitation flag). Safe harbor scope depends
on the intermediary type (conduit/caching/hosting) and the applicable
regime.

### 1.6 Evidence and chain of custody
For court-defensibility, capture each infringing URL into a tamper-evident
store: raw bytes + JSON sidecar (URL, fetch timestamp UTC, HTTP status,
headers, SHA-256, method), sealed with an HMAC-SHA256 custody signature and a
cumulative chain hash linking all records in order. Verification detects any
post-capture tampering.

Knowledge categories covered:
- Copyright law (Berne, DMCA 512, EU DSM Art. 17, per-country)
- Takedown notice requirements (identification, good faith, perjury clause)
- Detection methods (content fingerprinting, perceptual hashing, watermark)
- Cross-border jurisdiction and safe harbor
- Counter-notice and putback process
- Evidence and chain of custody

### 1.7 Evidence hierarchy (this domain)
- **Tier 1**: systematic review / meta-analysis / official standard (ISO,
  WIPO, UNESCO, official treaty text, statute).
- **Tier 2**: peer-reviewed academic paper / RCT / doctrinal law review.
- **Tier 3**: industry report / professional association guideline /
  official guidance.
- **Tier 4**: news / blog / vendor material.

---

## 2. Key Research Papers and Standards

| Title | Authors | Year | Venue | DOI/URL | Tier |
|------|---------|------|-------|---------|------|
| A survey on content-based copy detection | Lu, H.-S. et al. | 2013 | IEEE Trans. Multimedia | 10.1109/TMM.2013.2241389 | 1 |
| Perceptual hashing for image identification | Zauner, Riess, Uhl | 2011 | Int. J. Digit. Crime Forensics | 10.4018/jdcf.2011010104 | 2 |
| Efficient near-duplicate detection and data-independent similarity search for multimedia | Chen et al. | 2010 | IEEE Data Eng. Bull. | 10.1109/MD.2010.1 | 2 |
| DMCA takedown studies | Urban, Quilter | 2006 | UC Berkeley Pub. Law Research Paper | 10.15779/Z28888 | 2 |
| Copyright in the Digital Era: Building the Case for Optimal Enforcement | Quintais | 2020 | IIC - Int. Rev. Intellect. Prop. Compet. Law | 10.1007/s40319-020-00936-y | 2 |
| The EU Digital Single Market Copyright Directive and online-platform liability | Husovec | 2020 | JIPITEC | 10.2139/ssrn.3515373 | 2 |
| Content-based image retrieval using perceptual hashing | Venkatesan, Koon, Jakobsson | 2000 | US Patent / academic ref | 10.1109/ICASSP.2000.861342 | 3 |
| Lumen Database - takedown notice transparency archive | Berkman Klein Center | ongoing | lumendatabase.org | https://lumendatabase.org | 3 |

Authoritative sources registered:
- Journal of Intellectual Property Law - Oxford
- International Journal of Law and Information Technology - Springer
- Computer Law and Security Review - Elsevier
- I/S: A Journal of Law and Policy for the Information Society
- Big Data and Society - SAGE
- WIPO (wipo.int); US Copyright Office (copyright.gov); EU Commission

---

## 3. State-of-the-Art Methods and Tools

State of the art: perceptual + neural hashing for near-duplicate detection
(DeepPerceptHash, SSDeep for content), blockchain timestamping for ownership
evidence (e.g., Proof of Existence, PoE), automated cross-platform notice
pipelines (Lumen API, platform DMCA APIs), EU Art. 17 upload-filtering
compliance tooling, and standardized chain-of-custody capture. Crawl targets:
Comput. Law Secur. Rev., Int. J. Law Inf. Technol., J. Intellect. Property
Law, IEEE Trans. Multimedia, ArXiv cs.CR/cs.CY/cs.MM.

Detection thresholds used by this skill (64-bit perceptual hashes):
- pHash match: Hamming distance <= 8 bits.
- dHash match: <= 10 bits; aHash match: <= 12 bits.
- SHA-256 equality = exact byte copy (100% confidence).
- Minimum confidence for "matched" = 85%.

---

## 4. Authoritative Data Sources

### 4.1 Domain authoritative sources
- WIPO - wipo.int (copyright treaties, Berne Convention, WCT, WPPT)
- US Copyright Office - copyright.gov (DMCA 17 USC 512, directory of agents)
- EU DSM Directive (Art. 17) / E-Commerce Directive 2000/31/EC
- Lumen Database - lumendatabase.org (takedown archive)
- DMCA.com / takedown templates
- Google DMCA / Transparency Report
- National copyright offices (per-country procedures)

### 4.2 Academic and research sources
- Journal of Intellectual Property Law - Oxford
- International Journal of Law and Information Technology - Springer
- Computer Law and Security Review - Elsevier
- I/S: A Journal of Law and Policy for the Information Society
- Big Data and Society - SAGE
- Semantic Scholar / Google Scholar - keyword clusters: DMCA takedown,
  copyright detection, content fingerprinting, perceptual hash

### 4.3 Platform designated agents (static fallback, see config)
YouTube, Google, Facebook, Instagram, X (Twitter), TikTok, Reddit, Twitch,
GitHub, Pinterest. Live agent registry lookups augment this fallback.

---

## 5. Analytical Frameworks

Knowledge categories covered:
- Copyright law (Berne, DMCA 512, EU DSM Art. 17, per-country)
- Takedown notice requirements (identification, good faith, perjury clause)
- Detection methods (content fingerprinting, perceptual hashing, watermark)
- Cross-border jurisdiction and safe harbor
- Counter-notice and putback process
- Evidence and chain of custody

Cross-reference the sub-skill workflows in `skills/*.md` for the domain
methods applied at each step. The fixed bookends (requirements -> evidence ->
core analysis -> knowledge -> synthesis -> quality gate) are mandatory;
the core analysis sub-skill implements the domain-specific methods via the
Python toolchain in `tools/`.

---

## 6. Self-Update Protocol

- **Crawl pipeline:** `tools/knowledge_updater.py` (sourced from
  `config.dmca_config.KNOWLEDGE_CONFIG`).
- **Schedule:** weekly academic (Mondays 08:00) + daily news (07:00);
  documented in `CLAUDE.md`.
- **Dedup:** SHA-256 of DOI/URL (case/whitespace-insensitive).
- **Scoring:** composite 0-10 = recency(0.4) + keyword_relevance(0.4) +
  citation_count(0.2).
- **Crawl targets:** ArXiv categories cs.CR, cs.CY, cs.MM, cs.IR; Semantic
  Scholar keyword clusters; RSS feeds: WIPO, US Copyright Office, EFF,
  Lumen Database, AIP.
- **Gap-fill:** sub-knowledge-updater flags missing values as crawl queries.
- **Append rule:** new entries appended under Section 7 with date stamp +
  relevance score. Never hand-edit Section 7.

---

## 7. Knowledge Update Log

_(Appended automatically by the crawl pipeline. Baseline seeded with the
references in Section 2.)_
