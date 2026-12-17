# Security policy

## Supported versions

The latest release on the default branch receives security fixes.

## Reporting a vulnerability

Please do not open public issues for security problems. Report them privately
to the maintainer contact listed in the repository settings (the private
contact is not yet documented here - owner decision).

Include: affected version, a minimal reproduction, and the impact you
observed. MinimizerToken reads session exports and stores learned facts under
`~/.minimizertoken`; secret redaction and file permissions are security
relevant - if you find a leak path, report it privately.
