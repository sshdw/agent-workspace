-- Folders created_at migration 9.
-- Unblocks Folder.created_at required by docs/03-contracts/schemas/api.schema.json.
-- Backfill caveat: existing aw.folders rows have no prior timestamp and receive
-- migration-apply time via DEFAULT now().
ALTER TABLE aw.folders
    ADD COLUMN created_at timestamptz NOT NULL DEFAULT now();
