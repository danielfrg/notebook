package vault

import "time"

// SetNow replaces the clock of the package, for the recorder of tests/fixtures/go.
func SetNow(clock func() time.Time) { now = clock }
