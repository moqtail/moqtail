# moqtail-ssts

## 0.20.0

### Minor Changes

- [#511](https://github.com/moqtail/moqtail/pull/511) [`786093c`](https://github.com/moqtail/moqtail/commit/786093c726dcc3beb5f3274290fc2d25308b7c28) Thanks [@fatih-alperen](https://github.com/fatih-alperen)! - Add the SSTS Backpressure controller at private algorithm id `0xff04`.

  Backpressure measures active stream depth at the tier currently being
  delivered and uses it to drive fast start, risk-scaled steady-state upshifts
  and intra-group downshifts. A subscriber can signal its latency budget,
  probing risk tolerance, upshift bounds and whether an overtaken group should
  be re-sent retroactively.

  The relay advertises the controller as opt-in, validates switching-set
  assignments against the algorithms it runs, tracks per-group forwarding
  decisions, and replaces an overtaken group from the relay cache when the
  replacement can start at the beginning of the subgroup. Only one switching
  set may be assigned to Backpressure per connection; other sets may use the
  default allocation algorithm.

  The crate also adds ASD as the legacy stream-depth reference and a
  perfect-knowledge oracle for testbed comparisons. Their private ids are
  implementation-assigned and may change before registration.

  The connection-wide `ssts_discard_timeout` setting is removed; discard
  deadlines now come only from the switching set's negotiated latency budget.
  Datagrams on switching-set tracks are not forwarded yet and are dropped with
  one debug line per subscription.

## 0.15.0

### Minor Changes

- [#391](https://github.com/moqtail/moqtail/pull/391) [`fbec509`](https://github.com/moqtail/moqtail/commit/fbec5094b0be8fbb1431801093d091444c331a53) - - Changes related to draft-18 compatibility
  - Added SSTS (Sender Side Track Switching) support, gated behind `--ssts-enable` since the setup option and the message parameter it uses are provisional on an unadopted draft. Also implements the default ABR algorithm and a backpressure based experimental algorithm. Algorithms live in the `moqtail-ssts` crate.
  - Rename warp to cmsf and make catalog version string
  - Refactor enums to use tryFrom for cleaner API
  - Keep a publication alive when the peer moves its Forward State, and report the move through onForwardStateChange
  - Tell onPeerPublishDone which request the PUBLISH_DONE ended
  - Fix(moqtail-ts): stop TerminationCode.tryFrom throwing on five valid enum values
  - Client: add a subscribe-namespace command, receive objects for the tracks SUBSCRIBE_TRACKS is handed, cancel a prefix subscription by resetting its request stream, and report REQUEST_ERROR with its code and reason
  - Handle malformed FETCH track on end client
  - Helper function to validate subgroup priority in FETCH
  - Check prior id gaps for malformed track
  - Relay: reset downstream FETCH on malformed upstream track
  - Relay: handle objects received before FETCH_OK
  - Relay: report stream closed for empty FETCHes
