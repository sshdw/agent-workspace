-- Usage migration 7.
-- rate_limited and budget window columns already live in 0001_foundation.
-- This migration adds no catalog objects.
-- Production adapter registration is absent. OQ-007 remains open.
-- E2E-25 stays blocked until approved live host telemetry exists.
DO $$ BEGIN
    NULL;
END $$;
