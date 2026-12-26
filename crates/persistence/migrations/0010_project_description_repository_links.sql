-- Project description and repository link migration 10.
-- Stores Project.description and the revision and archived state of a repository
-- link, as required by docs/03-contracts/schemas/api.schema.json.
-- Existing projects keep no description. Existing links start active at revision 1.
ALTER TABLE aw.projects
    ADD COLUMN description text;

ALTER TABLE aw.project_repositories
    ADD COLUMN revision aw.positive_revision NOT NULL DEFAULT 1,
    ADD COLUMN archived_at timestamptz;
