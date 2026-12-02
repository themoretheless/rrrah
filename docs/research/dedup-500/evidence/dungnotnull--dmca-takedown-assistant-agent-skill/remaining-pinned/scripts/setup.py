# -*- coding: utf-8 -*-
"""Development environment setup script for dmca-takedown-assistant.

This script automates the setup process for development and production
environments, including dependency installation, directory creation,
and configuration validation.
"""
from __future__ import annotations

import argparse
import json
import logging
import os
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Dict, List, Optional


logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s - %(name)s - %(levelname)s - %(message)s"
)
logger = logging.getLogger(__name__)


class SetupError(Exception):
    """Base exception for setup errors."""
    pass


def check_python_version(min_version: tuple = (3, 11)) -> bool:
    """Check if Python version meets minimum requirements."""
    current = sys.version_info[:2]
    if current < min_version:
        logger.error(
            f"Python {min_version[0]}.{min_version[1]}+ required, "
            f"found {current[0]}.{current[1]}"
        )
        return False
    logger.info(f"Python version check passed: {current[0]}.{current[1]}")
    return True


def install_dependencies(
    requirements_path: Optional[Path] = None,
    upgrade: bool = False,
) -> bool:
    """Install Python dependencies from requirements file."""
    if requirements_path is None:
        requirements_path = Path(__file__).parent.parent / "requirements.txt"

    if not requirements_path.exists():
        logger.error(f"Requirements file not found: {requirements_path}")
        return False

    cmd = [sys.executable, "-m", "pip", "install"]
    if upgrade:
        cmd.append("--upgrade")
    cmd.extend(["-r", str(requirements_path)])

    logger.info(f"Installing dependencies from {requirements_path}")
    try:
        subprocess.run(cmd, check=True, capture_output=True, text=True)
        logger.info("Dependencies installed successfully")
        return True
    except subprocess.CalledProcessError as e:
        logger.error(f"Failed to install dependencies: {e.stderr}")
        return False


def create_directories(
    base_dir: Path,
    directories: List[str],
) -> bool:
    """Create required directory structure."""
    logger.info("Creating directory structure...")
    try:
        for dir_name in directories:
            dir_path = base_dir / dir_name
            dir_path.mkdir(parents=True, exist_ok=True)
            logger.info(f"Created: {dir_path}")
        return True
    except Exception as e:
        logger.error(f"Failed to create directories: {e}")
        return False


def validate_configuration(
    config_path: Optional[Path] = None,
) -> bool:
    """Validate project configuration files."""
    if config_path is None:
        config_path = Path(__file__).parent.parent / "config"

    logger.info("Validating configuration...")

    # Check if config directory exists
    if not config_path.exists():
        logger.error(f"Config directory not found: {config_path}")
        return False

    # Check for required config files
    required_files = ["dmca_config.py", "__init__.py"]
    for filename in required_files:
        filepath = config_path / filename
        if not filepath.exists():
            logger.error(f"Required config file missing: {filename}")
            return False

    # Try to import and validate config
    try:
        sys.path.insert(0, str(config_path))
        import dmca_config

        # Check required attributes
        required_attrs = [
            "VERSION",
            "SKILL_NAME",
            "JURISDICTIONS",
            "PLATFORM_AGENTS",
            "NOTICE_ELEMENTS",
            "KNOWLEDGE_CONFIG",
        ]
        for attr in required_attrs:
            if not hasattr(dmca_config, attr):
                logger.error(f"Config missing required attribute: {attr}")
                return False

        logger.info(f"Configuration valid: {dmca_config.SKILL_NAME} v{dmca_config.VERSION}")
        return True

    except ImportError as e:
        logger.error(f"Failed to import config: {e}")
        return False
    except Exception as e:
        logger.error(f"Config validation error: {e}")
        return False
    finally:
        # Clean up sys.path
        if str(config_path) in sys.path:
            sys.path.remove(str(config_path))


def create_environment_file(
    env_file: Path,
    example_file: Optional[Path] = None,
) -> bool:
    """Create .env file from example if it doesn't exist."""
    if env_file.exists():
        logger.info(f"Environment file already exists: {env_file}")
        return True

    logger.info(f"Creating environment file: {env_file}")

    default_env = """
# DMCA Takedown Assistant Configuration
# Copy this file to .env and configure as needed

# Evidence Storage
DMCA_EVIDENCE_DIR=./evidence_store

# Logging
DMCA_LOG_LEVEL=INFO

# Cache Configuration
DMCA_CACHE_TTL=3600

# Execution Configuration
DMCA_TIMEOUT=120
DMCA_MAX_RETRIES=3

# Rate Limiting
DMCA_MAX_CALLS_PER_MINUTE=60
DMCA_MAX_CALLS_PER_HOUR=1000

# Circuit Breaker
DMCA_CIRCUIT_FAILURE_THRESHOLD=5
DMCA_CIRCUIT_TIMEOUT_SECONDS=60
"""

    try:
        env_file.write_text(default_env.strip(), encoding="utf-8")
        logger.info("Environment file created successfully")
        return True
    except Exception as e:
        logger.error(f"Failed to create environment file: {e}")
        return False


def setup_git_hooks(
    git_dir: Path,
    hooks: List[str] = ["pre-commit", "pre-push"],
) -> bool:
    """Set up git hooks for development."""
    hooks_dir = git_dir / "hooks"
    if not hooks_dir.exists():
        logger.info("Not a git repository, skipping git hooks")
        return True

    logger.info("Setting up git hooks...")

    # Create pre-commit hook
    pre_commit_content = """#!/bin/bash
# DMCA Takedown Assistant pre-commit hook

echo "Running validation..."

# Validate project structure
python tools/validate_project.py
if [ $? -ne 0 ]; then
    echo "Project validation failed. Commit aborted."
    exit 1
fi

# Run tests (optional, can be slow)
# python tools/run_test_scenarios.py --all

echo "Validation passed. Proceeding with commit."
exit 0
"""

    try:
        for hook_name in hooks:
            hook_path = hooks_dir / hook_name
            hook_path.write_text(pre_commit_content, encoding="utf-8")
            hook_path.chmod(0o755)
            logger.info(f"Created git hook: {hook_name}")
        return True
    except Exception as e:
        logger.error(f"Failed to create git hooks: {e}")
        return False


def run_initial_tests(
    project_dir: Path,
) -> bool:
    """Run initial validation tests."""
    logger.info("Running initial tests...")

    # Test 1: Validate project structure
    validate_script = project_dir / "tools" / "validate_project.py"
    if not validate_script.exists():
        logger.warning("Validation script not found, skipping initial tests")
        return True

    try:
        result = subprocess.run(
            [sys.executable, str(validate_script)],
            cwd=project_dir,
            capture_output=True,
            text=True,
            timeout=60,
        )

        if result.returncode != 0:
            logger.error(f"Initial tests failed:\n{result.stdout}\n{result.stderr}")
            return False

        logger.info(f"Initial tests passed:\n{result.stdout}")
        return True

    except subprocess.TimeoutExpired:
        logger.error("Initial tests timed out")
        return False
    except Exception as e:
        logger.error(f"Failed to run initial tests: {e}")
        return False


def initialize_knowledge_base(
    brain_path: Path,
) -> bool:
    """Initialize the knowledge base if it doesn't exist."""
    if brain_path.exists():
        logger.info("Knowledge base already exists")
        return True

    logger.info(f"Creating knowledge base: {brain_path}")

    initial_content = """# SECOND-KNOWLEDGE-BRAIN.md - Knowledge Base for dmca-takedown-assistant

## Section 1: Core Methods and Frameworks
This section contains the fundamental methods and frameworks used in Digital Copyright Enforcement and DMCA Takedown Automation.

## Section 2: Key Papers and Research (with DOIs)
This section contains authoritative academic papers with DOIs for proper citation.

## Section 3: State of the Art (SOTA)
Current state-of-the-art methods and technologies in the field.

## Section 4: Data Sources and Quality
Authoritative data sources and their quality assessments.

## Section 5: Frameworks and Standards
Relevant frameworks, standards, and best practices.

## Section 6: Self-Update Protocol
Guidelines for automated knowledge base updates.

## Section 7: Update Log (AUTOMATIC - DO NOT EDIT)
This section is automatically maintained by tools/knowledge_updater.py.

---

## Update Log

### 2026-07-20
- Knowledge base initialized during setup
"""

    try:
        brain_path.parent.mkdir(parents=True, exist_ok=True)
        brain_path.write_text(initial_content, encoding="utf-8")
        logger.info("Knowledge base initialized")
        return True
    except Exception as e:
        logger.error(f"Failed to initialize knowledge base: {e}")
        return False


def generate_progression_file(
    progression_file: Path,
    skill_id: int = 172,
) -> bool:
    """Generate the progression.json tracking file."""
    if progression_file.exists():
        logger.info("Progression file already exists")
        return True

    logger.info(f"Creating progression file: {progression_file}")

    progression_data = {
        "skill_id": skill_id,
        "skill_name": "dmca-takedown-assistant",
        "status": "development",
        "phases": {
            "phase_0": {"status": "complete", "completion": 1.0},
            "phase_1": {"status": "complete", "completion": 1.0},
            "phase_2": {"status": "complete", "completion": 1.0},
            "phase_3": {"status": "complete", "completion": 1.0},
            "phase_4": {"status": "complete", "completion": 1.0},
            "phase_5": {"status": "complete", "completion": 1.0},
            "phase_6": {"status": "in_progress", "completion": 0.5},  # Architectural enhancement
        },
        "last_updated": "2026-07-20",
    }

    try:
        progression_file.write_text(
            json.dumps(progression_data, indent=2),
            encoding="utf-8",
        )
        logger.info("Progression file created")
        return True
    except Exception as e:
        logger.error(f"Failed to create progression file: {e}")
        return False


def main():
    """Main setup function."""
    parser = argparse.ArgumentParser(
        description="Setup dmca-takedown-assistant development environment"
    )
    parser.add_argument(
        "--skip-deps",
        action="store_true",
        help="Skip dependency installation",
    )
    parser.add_argument(
        "--upgrade",
        action="store_true",
        help="Upgrade dependencies during installation",
    )
    parser.add_argument(
        "--skip-tests",
        action="store_true",
        help="Skip initial validation tests",
    )
    parser.add_argument(
        "--dev",
        action="store_true",
        help="Setup for development (includes git hooks)",
    )

    args = parser.parse_args()

    # Determine project directory
    project_dir = Path(__file__).parent.parent
    logger.info(f"Setting up project at: {project_dir}")

    # Check Python version
    if not check_python_version():
        return 1

    # Install dependencies
    if not args.skip_deps:
        if not install_dependencies(upgrade=args.upgrade):
            return 1

    # Create directory structure
    directories = [
        "config",
        "tools",
        "skills",
        "tests",
        "scripts",
        "references",
        "assets",
        "architecture",
        "evidence_store",
        "logs",
    ]
    if not create_directories(project_dir, directories):
        return 1

    # Validate configuration
    if not validate_configuration():
        return 1

    # Create environment file
    env_file = project_dir / ".env"
    if not create_environment_file(env_file):
        return 1

    # Initialize knowledge base
    brain_path = project_dir / "SECOND-KNOWLEDGE-BRAIN.md"
    if not initialize_knowledge_base(brain_path):
        return 1

    # Generate progression file
    progression_file = project_dir / "progression.json"
    if not generate_progression_file(progression_file):
        return 1

    # Setup git hooks for development
    if args.dev:
        git_dir = project_dir / ".git"
        if git_dir.exists():
            setup_git_hooks(git_dir)

    # Run initial tests
    if not args.skip_tests:
        if not run_initial_tests(project_dir):
            logger.warning("Initial tests failed, but setup completed")

    logger.info("=" * 60)
    logger.info("Setup completed successfully!")
    logger.info("=" * 60)
    logger.info(f"Project directory: {project_dir}")
    logger.info(f"Environment file: {env_file}")
    logger.info(f"Knowledge base: {brain_path}")
    logger.info("")
    logger.info("Next steps:")
    logger.info("1. Review and configure .env file")
    logger.info("2. Run: python tools/run_test_scenarios.py --all")
    logger.info("3. Run: python tools/dmca_cli.py --help")
    logger.info("")

    return 0


if __name__ == "__main__":
    sys.exit(main())
