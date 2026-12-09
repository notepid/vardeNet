# Changelog

All notable changes to VardeNet. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

Versions follow what goes over the air. A patch version (0.1.x) works in a net with every
other node of the same minor version, whatever else it adds or fixes. The minor version
(0.x) goes up only when the protocol between nodes changes so that old and new nodes can
no longer work together: every node of a net must then run the same minor version.

## [Unreleased]

## [0.1.0] - 2026-12-09

First release: circuits over any number of hops between programs that speak the VARA
host interface.

### Added
- **Several radios per node.** A node can drive several VardeFM modems. Each neighbour is
  reached on one of them, and a relay with a radio towards each side keeps both link
  sessions up. See "Several radios" in the README. (#1)
- **Release archives.** Every pull request and every push to `main` builds the program
  for Windows, Linux (PC and Raspberry Pi) and macOS, and a version tag publishes the
  archives as a GitHub release.
