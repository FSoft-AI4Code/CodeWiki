"""Stops `pip install` of this repository with a clear message.

CodeWiki 3 is a Rust program, not a Python package. The command from the old
README, `pip install git+https://github.com/FSoft-AI4Code/CodeWiki.git`, lands
here. Without this file pip would fail with an error that explains nothing.
"""

import sys

MESSAGE = """
======================================================================
CodeWiki 3 is a Rust program. It is no longer installed with pip.

Install CodeWiki 3 (Linux, macOS):
  curl -fsSL https://raw.githubusercontent.com/FSoft-AI4Code/CodeWiki/main/install.sh | sh

Install CodeWiki 3 (Windows PowerShell):
  irm https://raw.githubusercontent.com/FSoft-AI4Code/CodeWiki/main/install.ps1 | iex

The Python version (2.x) still installs, but it is no longer maintained:
  pip install git+https://github.com/FSoft-AI4Code/CodeWiki.git@python
======================================================================
"""

sys.exit(MESSAGE)
