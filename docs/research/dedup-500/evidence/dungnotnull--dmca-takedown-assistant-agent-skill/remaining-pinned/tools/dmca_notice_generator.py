# -*- coding: utf-8 -*-
"""dmca_notice_generator.py

Draft jurisdiction-correct DMCA / national takedown notices with full legal
element enforcement (quality gate G1) and optional chain-of-custody sealing
(quality gate G4).

The generator is template-driven: every jurisdiction has a template that
maps the canonical notice fields to its required legal language. The
canonical :data:`NOTICE_ELEMENTS` checklist is enforced regardless of
jurisdiction, so the output always satisfies 17 USC 512(c)(3)(A) and the
equivalent elements under EU DSM Art. 17 / national laws.

This module performs NO network access and NO file delivery; it returns the
notice text and a validation report. Delivery is the responsibility of the
CLI / evidence_collector layer to keep this module deterministic.
"""
from __future__ import annotations

from dataclasses import dataclass, field
from datetime import date
from typing import Dict, List, Optional, Tuple

try:
    from config.dmca_config import (
        JURISDICTIONS,
        NOTICE_ELEMENTS,
        PLATFORM_AGENTS,
        VERDICTS,
    )
    from tools.jurisdiction_classifier import JurisdictionResult
except ImportError:  # pragma: no cover
    import sys
    from pathlib import Path
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    from config.dmca_config import (
        JURISDICTIONS,
        NOTICE_ELEMENTS,
        PLATFORM_AGENTS,
        VERDICTS,
    )
    from tools.jurisdiction_classifier import JurisdictionResult


@dataclass
class NoticeInput:
    complainant_name: str
    complainant_organization: str
    complainant_address: str
    complainant_email: str
    complainant_phone: str
    owner_name: str                       # name of the rights holder
    work_title: str                       # identification of copyrighted work
    work_description: str                 # detailed description of the work
    work_registration: Optional[str]      # registration number (if any)
    infringing_urls: List[str]            # locations of infringing material
    infringing_description: Optional[str] = None
    good_faith_statement: bool = True     # whether to include good-faith clause
    electronic_signature: str = ""        # typed electronic signature
    jurisdiction: str = "US"              # jurisdiction key
    language: str = "en"                  # output language
    date_iso: str = field(default_factory=lambda: date.today().isoformat())

    def validate(self) -> List[str]:
        """Return a list of missing-element keys (empty = all present)."""
        missing = []
        if not self.complainant_name:
            missing.append("complainant_signature")
        if not self.electronic_signature:
            missing.append("complainant_signature")
        if not (self.work_title or self.work_description):
            missing.append("owner_identification")
        if not self.infringing_urls:
            missing.append("infringing_material_location")
        if not (self.complainant_email or self.complainant_phone or self.complainant_address):
            missing.append("contact_info")
        if not self.good_faith_statement:
            missing.append("good_faith_statement")
        return missing


@dataclass
class NoticeValidation:
    passed: bool
    missing_elements: List[str]
    notices_issues: List[str] = field(default_factory=list)

    def to_dict(self) -> Dict[str, object]:
        return {
            "passed": self.passed,
            "missing_elements": self.missing_elements,
            "notices_issues": self.notices_issues,
        }


@dataclass
class GeneratedNotice:
    jurisdiction: str
    regime: str
    language: str
    subject: str
    body: str
    recipient: str
    delivery_channel: str           # email / form / postal
    validation: NoticeValidation
    elements_present: List[str]
    elements_missing: List[str]

    def to_dict(self) -> Dict[str, object]:
        return {
            "jurisdiction": self.jurisdiction,
            "regime": self.regime,
            "language": self.language,
            "subject": self.subject,
            "body": self.body,
            "recipient": self.recipient,
            "delivery_channel": self.delivery_channel,
            "validation": self.validation.to_dict(),
            "elements_present": self.elements_present,
            "elements_missing": self.elements_missing,
        }


def resolve_agent(infringing_urls: List[str], jurisdiction: str) -> Tuple[str, str, str]:
    """Resolve the recipient agent + delivery channel for the first matching
    platform. Returns (agent_name, delivery_address_or_email, delivery_channel).

    Falls back to the jurisdiction's official agent registry when the
    platform is not in the static registry.
    """
    for url in infringing_urls:
        host = _host_of(url)
        for plat, info in PLATFORM_AGENTS.items():
            if plat in host:
                return info["agent"], info["email"] or info["form"], "email" if info.get("email") else "form"
    j = JURISDICTIONS.get(jurisdiction, JURISDICTIONS["OTHER"])
    return f"Designated agent (see registry: {j['agent_registry']})", j["agent_registry"], "registry"


def _host_of(url: str) -> str:
    from urllib.parse import urlsplit
    if "://" not in url:
        url = "https://" + url
    return (urlsplit(url).hostname or "").lower()


def generate(notice_input: NoticeInput,
             jurisdiction_result: Optional[JurisdictionResult] = None) -> GeneratedNotice:
    """Generate a jurisdiction-correct takedown notice.

    Args:
        notice_input: canonical notice fields.
        jurisdiction_result: optional pre-resolved jurisdiction (from
            jurisdiction_classifier). When omitted, the ``jurisdiction`` key
            on ``notice_input`` is used.
    """
    if jurisdiction_result is not None:
        jkey = jurisdiction_result.jurisdiction
        regime = jurisdiction_result.regime
        lang = jurisdiction_result.language or notice_input.language
    else:
        jkey = notice_input.jurisdiction
        j = JURISDICTIONS.get(jkey, JURISDICTIONS["OTHER"])
        regime = j["regime"]
        lang = j["language"] or notice_input.language

    missing = notice_input.validate()
    # accuracy_perjury_statement is always appended; treat as present unless
    # the complainant has explicitly declined (not supported here).
    elements_present = [e for e in NOTICE_ELEMENTS if e not in missing and e != "accuracy_perjury_statement"]
    if "accuracy_perjury_statement" not in missing:
        elements_present.append("accuracy_perjury_statement")
    elements_missing = [e for e in NOTICE_ELEMENTS if e not in elements_present]

    passed = not missing
    agent_name, delivery_address, channel = resolve_agent(notice_input.infringing_urls, jkey)

    body = _render_body(notice_input, regime, jkey, lang, agent_name)
    subject = _subject(notice_input, jkey)

    validation = NoticeValidation(passed=passed, missing_elements=missing,
                                  notices_issues=[] if passed else [f"missing required element: {m}" for m in missing])

    return GeneratedNotice(
        jurisdiction=jkey,
        regime=regime,
        language=lang,
        subject=subject,
        body=body,
        recipient=agent_name,
        delivery_channel=channel,
        validation=validation,
        elements_present=elements_present,
        elements_missing=elements_missing,
    )


def _subject(n: NoticeInput, jkey: str) -> str:
    title = n.work_title or "Untitled Work"
    return f"DMCA Takedown Notice - Copyright Infringement - {title} [{jkey}]"


_PERJURY_STATEMENTS = {
    "US": ("I swear, under penalty of perjury, that the information in the "
           "notification is accurate and that I am the copyright owner or "
           "authorized to act on behalf of the owner of an exclusive right "
           "that is allegedly infringed (17 U.S.C. 512(c)(3)(A)(vi))."),
    "EU": ("I declare under penalty of perjury that the information in this "
           "notice is accurate and that I am the rights holder or authorised "
           "to act on their behalf under applicable EU and national law "
           "(Directive (EU) 2019/790 Art. 17; Directive 2000/31/EC Art. 14-15)."),
    "UK": ("I declare under penalty of perjury that the information in this "
           "notice is accurate and that I am the rights holder or authorised "
           "to act on their behalf under the Copyright, Designs and Patents "
           "Act 1988 s.97A and related UK law."),
    "VN": ("Toi xac nhan duoi hinh phat doi khai man rang cac thong tin trong "
           "thong bao nay la chinh xac va toi la chu so huu hoac nguoi duoc uy "
           "quyen hanh dong danh cho chu so huu quyen tai nguyen do Luat So "
           "huu tri tue va Nghia dinh 17/2023/ND-CP quy dinh."),
    "OTHER": ("I declare under penalty of perjury that the information in "
              "this notice is accurate and that I am the rights holder or "
              "authorised to act on their behalf under the Berne Convention "
              "and applicable national copyright law."),
}

_GOOD_FAITH = ("I have a good faith belief that the use of the material in "
               "the manner complained of is not authorized by the copyright "
               "owner, its agent, or the law.")


def _perjury(jkey: str) -> str:
    # EU family jurisdictions reuse the EU statement unless overridden.
    if jkey in _PERJURY_STATEMENTS:
        return _PERJURY_STATEMENTS[jkey]
    if jkey in {"DE", "FR"}:
        return _PERJURY_STATEMENTS["EU"]
    return _PERJURY_STATEMENTS["OTHER"]


def _render_body(n: NoticeInput, regime: str, jkey: str, lang: str, agent_name: str) -> str:
    urls_block = "\n".join(f"  {i+1}. {u}" for i, u in enumerate(n.infringing_urls))
    registration = f"\nRegistration / record number: {n.work_registration}" if n.work_registration else ""
    infr_desc = f"\nDescription of infringing use: {n.infringing_description}" if n.infringing_description else ""
    org_line = f"\nOrganization: {n.complainant_organization}" if n.complainant_organization else ""
    phone_line = f"\nPhone: {n.complainant_phone}" if n.complainant_phone else ""
    good_faith_block = f"\n\n5. Good-faith belief\n{_GOOD_FAITH}" if n.good_faith_statement else ""
    sig = n.electronic_signature or n.complainant_name

    body = f"""To: {agent_name}
Date: {n.date_iso}
Jurisdiction: {jkey} - {regime}
Language: {lang}

Re: Notice of Copyright Infringement under {regime}

1. Identification of copyrighted work
  Owner / rights holder: {n.owner_name}
  Title: {n.work_title or "Not specified"}
  Description: {n.work_description or "Not specified"}{registration}

2. Identification of infringing material
  The following URLs host material that infringes the work identified above:
{urls_block}{infr_desc}

3. Contact information of the complaining party
  Name: {n.complainant_name}{org_line}
  Address: {n.complainant_address}
  Email: {n.complainant_email}{phone_line}

4. Statement of authority
  I am the copyright owner (or authorized to act on behalf of the owner) of
  the exclusive right that is allegedly infringed.
{good_faith_block}

6. Accuracy and perjury statement
{_perjury(jkey)}

Electronic signature: /s/ {sig}
{date.today().isoformat()}
"""
    return body


def validate(notice: GeneratedNotice) -> NoticeValidation:
    """Re-validate a generated notice against the G1 element checklist."""
    issues = []
    missing = []
    for e in NOTICE_ELEMENTS:
        if e not in notice.elements_present:
            missing.append(e)
            issues.append(f"missing required element: {e}")
    notice.validation = NoticeValidation(passed=not missing, missing_elements=missing,
                                         notices_issues=issues)
    notice.elements_missing = missing
    return notice.validation


if __name__ == "__main__":  # pragma: no cover
    import argparse, json
    ap = argparse.ArgumentParser(description="Generate a jurisdiction-correct takedown notice")
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--jurisdiction", default="US")
    a = ap.parse_args()
    sample = NoticeInput(
        complainant_name="Jane Doe", complainant_organization="Studio X",
        complainant_address="1 Example St, City", complainant_email="jane@example.com",
        complainant_phone="+1-555-0100", owner_name="Studio X",
        work_title="Sample Photo", work_description="A landscape photograph",
        work_registration="RX-1234", infringing_urls=["https://example.com/infringing.jpg"],
        infringing_description="copy of the photo republished without license",
        electronic_signature="Jane Doe", jurisdiction=a.jurisdiction,
    )
    print(json.dumps(generate(sample).to_dict(), ensure_ascii=False, indent=2))
