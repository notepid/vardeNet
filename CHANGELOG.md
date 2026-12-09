# Changelog

All notable changes to VardeNet. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Until 1.0 a minor version bump (0.x) means the protocol between nodes changed: every node
of a net must run the same minor version.

## [Unreleased]

### Added
- **Several radios per node.** A node can drive several VardeFM modems. Each neighbour is
  reached on one of them, and a relay with a radio towards each side keeps both link
  sessions up. See "Several radios" in the README. (#1)
- **Release archives.** Every pull request and every push to `main` builds the program for Windows, Linux (PC and
  Raspberry Pi) and macOS, and a version tag publishes the archives as a GitHub release.

## [0.1.0]

First version, not released as archives: circuits over any number of hops between
programs that speak the VARA host interface, with one VardeFM modem per node.
