# -*- coding: utf-8 -*-
"""Enhanced production-grade CLI for DMCA Takedown Assistant.

This module provides a unified command-line interface with:
- Structured logging
- Error handling and recovery
- Performance metrics
- Graceful degradation
- Progress tracking
"""
from __future__ import annotations

import argparse
import json
import logging
import os
import sys
import traceback
from datetime import datetime
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple
import hashlib
import hmac

# Configure structured logging
logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s - %(name)s - %(levelname)s - %(message)s",
    handlers=[
        logging.StreamHandler(),
        logging.FileHandler("logs/dmca_cli.log", encoding="utf-8"),
    ],
)
logger = logging.getLogger(__name__)


class DMCAError(Exception):
    """Base exception for DMCA CLI errors."""

    def __init__(
        self,
        message: str,
        error_code: str = "UNKNOWN",
        details: Optional[Dict[str, Any]] = None,
    ):
        super().__init__(message)
        self.message = message
        self.error_code = error_code
        self.details = details or {}


class ValidationError(DMCAError):
    """Raised when input validation fails."""

    def __init__(self, message: str, field: str, value: Any):
        super().__init__(message, "VALIDATION_ERROR", {"field": field, "value": value})
        self.field = field
        self.value = value


class ExecutionError(DMCAError):
    """Raised when execution fails."""

    def __init__(self, message: str, step: str, cause: Optional[Exception] = None):
        super().__init__(
            message,
            "EXECUTION_ERROR",
            {"step": step, "cause": str(cause) if cause else None},
        )
        self.step = step
        self.cause = cause


class DegradationError(DMCAError):
    """Raised when execution degrades."""

    def __init__(
        self,
        message: str,
        level: int,
        fallback_available: bool,
    ):
        super().__init__(
            message,
            "DEGRADATION_ERROR",
            {"level": level, "fallback_available": fallback_available},
        )
        self.level = level
        self.fallback_available = fallback_available


class PerformanceMetrics:
    """Track execution performance metrics."""

    def __init__(self) -> None:
        self.start_time: Optional[datetime] = None
        self.end_time: Optional[datetime] = None
        self.steps: List[Dict[str, Any]] = []
        self.degradation_level: int = 0
        self.cache_hits: int = 0
        self.cache_misses: int = 0

    def start(self) -> None:
        """Start metrics collection."""
        self.start_time = datetime.now()

    def end(self) -> None:
        """End metrics collection."""
        self.end_time = datetime.now()

    def record_step(
        self,
        step_name: str,
        duration_ms: float,
        success: bool,
        details: Optional[Dict[str, Any]] = None,
    ) -> None:
        """Record a step execution."""
        self.steps.append({
            "name": step_name,
            "duration_ms": duration_ms,
            "success": success,
            "timestamp": datetime.now().isoformat(),
            "details": details or {},
        })

    def get_summary(self) -> Dict[str, Any]:
        """Get metrics summary."""
        total_duration = 0.0
        if self.start_time and self.end_time:
            total_duration = (self.end_time - self.start_time).total_seconds() * 1000

        return {
            "total_duration_ms": total_duration,
            "total_steps": len(self.steps),
            "successful_steps": sum(1 for s in self.steps if s["success"]),
            "failed_steps": sum(1 for s in self.steps if not s["success"]),
            "degradation_level": self.degradation_level,
            "cache_hits": self.cache_hits,
            "cache_misses": self.cache_misses,
            "steps": self.steps,
        }


class EvidenceSealer:
    """Seal evidence with HMAC-SHA256 for tamper evidence."""

    def __init__(self, secret_key: Optional[bytes] = None) -> None:
        # In production, use proper key from secure storage
        self.secret_key = secret_key or b"dmca-takedown-assistant-evidence-key"

    def seal(self, data: Dict[str, Any]) -> Dict[str, Any]:
        """Seal data with HMAC-SHA256 signature."""
        # Serialize data
        content = json.dumps(data, sort_keys=True, default=str)
        timestamp = datetime.now().isoformat()

        # Create signature
        signature = hmac.new(
            self.secret_key,
            content.encode(),
            hashlib.sha256,
        ).hexdigest()

        return {
            "content": content,
            "signature": signature,
            "timestamp": timestamp,
            "algorithm": "HMAC-SHA256",
        }

    def verify(self, sealed_data: Dict[str, Any]) -> bool:
        """Verify sealed data integrity."""
        try:
            content = sealed_data["content"]
            provided_signature = sealed_data["signature"]

            computed_signature = hmac.new(
                self.secret_key,
                content.encode(),
                hashlib.sha256,
            ).hexdigest()

            return hmac.compare_digest(computed_signature, provided_signature)
        except Exception as e:
            logger.error(f"Verification failed: {e}")
            return False


class ProgressTracker:
    """Track and report execution progress."""

    def __init__(self, total_steps: int) -> None:
        self.total_steps = total_steps
        self.current_step = 0
        self.start_time = datetime.now()

    def advance(self, step_name: str) -> None:
        """Advance to next step."""
        self.current_step += 1
        progress_pct = (self.current_step / self.total_steps) * 100
        elapsed = (datetime.now() - self.start_time).total_seconds()

        logger.info(
            f"[{self.current_step}/{self.total_steps}] {step_name} "
            f"({progress_pct:.1f}%, {elapsed:.1f}s elapsed)"
        )

    def complete(self) -> None:
        """Mark completion."""
        elapsed = (datetime.now() - self.start_time).total_seconds()
        logger.info(f"Completed in {elapsed:.1f}s")


class DMCAEnhancedCLI:
    """Enhanced CLI with production features."""

    def __init__(self, config: Optional[Dict[str, Any]] = None) -> None:
        self.config = config or {}
        self.metrics = PerformanceMetrics()
        self.sealer = EvidenceSealer()
        self.degradation_level = 0

    def detect_infringement(
        self,
        query: Path,
        candidate: Path,
        output: Optional[Path] = None,
    ) -> Dict[str, Any]:
        """Detect infringement using perceptual hashing.

        Args:
            query: Path to copyrighted asset
            candidate: Path to suspected infringing asset
            output: Optional output path for results

        Returns:
            Detection results with confidence score
        """
        logger.info(f"Detecting infringement: query={query}, candidate={candidate}")
        step_start = datetime.now()

        try:
            # Import detector
            from infringement_detector import InfringementDetector

            detector = InfringementDetector()

            # Perform detection
            results = detector.detect_infringement(query, candidate)

            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("detect_infringement", duration_ms, True)

            # Save results if output specified
            if output:
                output.parent.mkdir(parents=True, exist_ok=True)
                with open(output, "w", encoding="utf-8") as f:
                    json.dump(results, f, indent=2)
                logger.info(f"Results saved to: {output}")

            return results

        except Exception as e:
            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("detect_infringement", duration_ms, False)
            raise ExecutionError("Detection failed", "detect_infringement", e) from e

    def classify_jurisdiction(
        self,
        urls: List[str],
        output: Optional[Path] = None,
    ) -> Dict[str, Any]:
        """Classify jurisdiction for given URLs.

        Args:
            urls: List of URLs to classify
            output: Optional output path for results

        Returns:
            Jurisdiction classification results
        """
        logger.info(f"Classifying jurisdiction for {len(urls)} URLs")
        step_start = datetime.now()

        try:
            from jurisdiction_classifier import JurisdictionClassifier

            classifier = JurisdictionClassifier()

            results = {}
            for url in urls:
                jurisdiction = classifier.classify(url)
                results[url] = jurisdiction

            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("classify_jurisdiction", duration_ms, True)

            if output:
                output.parent.mkdir(parents=True, exist_ok=True)
                with open(output, "w", encoding="utf-8") as f:
                    json.dump(results, f, indent=2)
                logger.info(f"Results saved to: {output}")

            return results

        except Exception as e:
            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("classify_jurisdiction", duration_ms, False)
            raise ExecutionError("Classification failed", "classify_jurisdiction", e) from e

    def generate_notice(
        self,
        spec: Dict[str, Any],
        output: Path,
        jurisdiction: Optional[str] = None,
    ) -> Dict[str, Any]:
        """Generate takedown notice from specification.

        Args:
            spec: Notice specification dictionary
            output: Output path for generated notice
            jurisdiction: Override jurisdiction

        Returns:
            Generated notice and validation results
        """
        logger.info(f"Generating notice for jurisdiction: {jurisdiction or 'auto'}")
        step_start = datetime.now()

        try:
            from dmca_notice_generator import DMCANoticeGenerator

            generator = DMCANoticeGenerator()

            # Validate notice elements (G1)
            validation = generator.validate_spec(spec)

            if not validation["valid"]:
                missing = validation.get("missing_elements", [])
                raise ValidationError(
                    f"Notice missing required elements: {missing}",
                    "notice_elements",
                    spec,
                )

            # Generate notice
            notice = generator.generate(spec, jurisdiction)

            # Seal notice
            sealed = self.sealer.seal(notice)

            # Write output
            output.parent.mkdir(parents=True, exist_ok=True)
            with open(output, "w", encoding="utf-8") as f:
                json.dump(sealed, f, indent=2)

            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("generate_notice", duration_ms, True)

            return {"notice": sealed, "validation": validation}

        except ValidationError:
            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("generate_notice", duration_ms, False)
            raise
        except Exception as e:
            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("generate_notice", duration_ms, False)
            raise ExecutionError("Notice generation failed", "generate_notice", e) from e

    def capture_evidence(
        self,
        url: str,
        case_id: str,
        output_dir: Optional[Path] = None,
    ) -> Dict[str, Any]:
        """Capture and seal evidence from URL.

        Args:
            url: URL to capture evidence from
            case_id: Case identifier for evidence chain
            output_dir: Output directory for evidence

        Returns:
            Sealed evidence record
        """
        logger.info(f"Capturing evidence from {url} for case {case_id}")
        step_start = datetime.now()

        try:
            from evidence_collector import EvidenceCollector

            collector = EvidenceCollector()

            # Capture evidence
            evidence = collector.capture(url, case_id)

            # Seal evidence
            sealed = self.sealer.seal(evidence)

            # Write output
            if output_dir is None:
                output_dir = Path("evidence_store") / case_id
            output_dir.mkdir(parents=True, exist_ok=True)

            timestamp = datetime.now().isoformat().replace(":", "-")
            output_path = output_dir / f"evidence_{timestamp}.json"

            with open(output_path, "w", encoding="utf-8") as f:
                json.dump(sealed, f, indent=2)

            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("capture_evidence", duration_ms, True)

            logger.info(f"Evidence sealed and saved to: {output_path}")

            return {"evidence": sealed, "path": str(output_path)}

        except Exception as e:
            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("capture_evidence", duration_ms, False)
            raise ExecutionError("Evidence capture failed", "capture_evidence", e) from e

    def verify_case(self, case_id: str) -> Dict[str, Any]:
        """Verify evidence chain for a case.

        Args:
            case_id: Case to verify

        Returns:
            Verification results
        """
        logger.info(f"Verifying evidence chain for case {case_id}")
        step_start = datetime.now()

        try:
            from evidence_collector import EvidenceCollector

            collector = EvidenceCollector()

            # Verify evidence chain
            verification = collector.verify_case(case_id)

            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("verify_case", duration_ms, True)

            return verification

        except Exception as e:
            duration_ms = (datetime.now() - step_start).total_seconds() * 1000
            self.metrics.record_step("verify_case", duration_ms, False)
            raise ExecutionError("Case verification failed", "verify_case", e) from e

    def run_pipeline(
        self,
        spec: Dict[str, Any],
        output_dir: Optional[Path] = None,
    ) -> Dict[str, Any]:
        """Run full detection → classification → notice → capture pipeline.

        Args:
            spec: Complete pipeline specification
            output_dir: Output directory for results

        Returns:
            Complete pipeline results with metrics
        """
        logger.info("Starting full DMCA enforcement pipeline")
        self.metrics.start()

        if output_dir is None:
            output_dir = Path(f"output/{spec.get('case_id', 'default')}")
        output_dir.mkdir(parents=True, exist_ok=True)

        # Setup progress tracker
        tracker = ProgressTracker(total_steps=5)

        try:
            # Step 1: Detect infringement
            tracker.advance("Detecting infringement")
            detection = self.detect_infringement(
                Path(spec["copyrighted_asset"]),
                Path(spec["suspected_asset"]),
                output=output_dir / "detection.json",
            )

            # Step 2: Classify jurisdiction
            tracker.advance("Classifying jurisdiction")
            urls = spec.get("infringing_urls", [])
            jurisdiction = self.classify_jurisdiction(
                urls,
                output=output_dir / "jurisdiction.json",
            )

            # Step 3: Generate notice
            tracker.advance("Generating takedown notice")
            notice_spec = {
                "complainant": spec["complainant"],
                "work": spec["work"],
                "infringement": detection,
                "jurisdiction": jurisdiction,
            }
            notice = self.generate_notice(
                notice_spec,
                output=output_dir / "notice.json",
            )

            # Step 4: Capture evidence
            tracker.advance("Capturing evidence")
            evidence_records = []
            for url in urls:
                evidence = self.capture_evidence(
                    url,
                    spec["case_id"],
                    output_dir=output_dir / "evidence",
                )
                evidence_records.append(evidence)

            # Step 5: Verify case
            tracker.advance("Verifying evidence chain")
            verification = self.verify_case(spec["case_id"])

            # Complete
            tracker.complete()
            self.metrics.end()

            # Compile results
            results = {
                "case_id": spec["case_id"],
                "detection": detection,
                "jurisdiction": jurisdiction,
                "notice": notice,
                "evidence": evidence_records,
                "verification": verification,
                "metrics": self.metrics.get_summary(),
                "timestamp": datetime.now().isoformat(),
            }

            # Save complete results
            results_path = output_dir / "complete_results.json"
            with open(results_path, "w", encoding="utf-8") as f:
                json.dump(results, f, indent=2)

            logger.info(f"Pipeline complete. Results saved to: {results_path}")

            return results

        except Exception as e:
            self.metrics.end()
            logger.error(f"Pipeline failed: {e}")
            raise


def create_parser() -> argparse.ArgumentParser:
    """Create CLI argument parser."""
    parser = argparse.ArgumentParser(
        description="DMCA Takedown Assistant - Enhanced CLI",
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )

    subparsers = parser.add_subparsers(dest="command", help="Command to execute")

    # Detect command
    detect_parser = subparsers.add_parser("detect", help="Detect infringement")
    detect_parser.add_argument(
        "--query",
        required=True,
        type=Path,
        help="Path to copyrighted asset",
    )
    detect_parser.add_argument(
        "--candidate",
        required=True,
        type=Path,
        help="Path to suspected infringing asset",
    )
    detect_parser.add_argument(
        "--output",
        "-o",
        type=Path,
        help="Output path for results",
    )

    # Classify command
    classify_parser = subparsers.add_parser("classify", help="Classify jurisdiction")
    classify_parser.add_argument(
        "urls",
        nargs="+",
        help="URLs to classify",
    )
    classify_parser.add_argument(
        "--output",
        "-o",
        type=Path,
        help="Output path for results",
    )

    # Notice command
    notice_parser = subparsers.add_parser("notice", help="Generate takedown notice")
    notice_parser.add_argument(
        "--spec",
        required=True,
        type=Path,
        help="Path to notice specification JSON",
    )
    notice_parser.add_argument(
        "--output",
        "-o",
        required=True,
        type=Path,
        help="Output path for notice",
    )
    notice_parser.add_argument(
        "--jurisdiction",
        help="Override jurisdiction",
    )

    # Capture command
    capture_parser = subparsers.add_parser("capture", help="Capture evidence")
    capture_parser.add_argument(
        "--url",
        required=True,
        help="URL to capture",
    )
    capture_parser.add_argument(
        "--case-id",
        required=True,
        help="Case identifier",
    )
    capture_parser.add_argument(
        "--output-dir",
        type=Path,
        help="Output directory",
    )

    # Verify command
    verify_parser = subparsers.add_parser("verify", help="Verify evidence chain")
    verify_parser.add_argument(
        "case_id",
        help="Case identifier",
    )

    # Pipeline command
    pipeline_parser = subparsers.add_parser("pipeline", help="Run full pipeline")
    pipeline_parser.add_argument(
        "--spec",
        required=True,
        type=Path,
        help="Path to pipeline specification JSON",
    )
    pipeline_parser.add_argument(
        "--output-dir",
        "-o",
        type=Path,
        help="Output directory",
    )

    return parser


def main():
    """Main entry point."""
    parser = create_parser()
    args = parser.parse_args()

    if not args.command:
        parser.print_help()
        return 1

    cli = DMCAEnhancedCLI()

    try:
        if args.command == "detect":
            results = cli.detect_infringement(args.query, args.candidate, args.output)
            print(json.dumps(results, indent=2))

        elif args.command == "classify":
            results = cli.classify_jurisdiction(args.urls, args.output)
            print(json.dumps(results, indent=2))

        elif args.command == "notice":
            with open(args.spec, "r", encoding="utf-8") as f:
                spec = json.load(f)
            results = cli.generate_notice(spec, args.output, args.jurisdiction)
            print(json.dumps(results, indent=2))

        elif args.command == "capture":
            results = cli.capture_evidence(args.url, args.case_id, args.output_dir)
            print(json.dumps(results, indent=2))

        elif args.command == "verify":
            results = cli.verify_case(args.case_id)
            print(json.dumps(results, indent=2))

        elif args.command == "pipeline":
            with open(args.spec, "r", encoding="utf-8") as f:
                spec = json.load(f)
            results = cli.run_pipeline(spec, args.output_dir)
            print(json.dumps(results, indent=2))

        return 0

    except DMCAError as e:
        logger.error(f"{e.error_code}: {e.message}")
        if e.details:
            logger.error(f"Details: {json.dumps(e.details, indent=2)}")
        return 1
    except Exception as e:
        logger.error(f"Unexpected error: {e}")
        logger.debug(traceback.format_exc())
        return 1


if __name__ == "__main__":
    sys.exit(main())
