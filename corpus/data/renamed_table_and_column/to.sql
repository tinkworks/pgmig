-- pgmig:rename table public.states statuses
-- pgmig:rename column public.statuses.title label
-- pgmig:data upsert public.statuses
CREATE TABLE statuses (code text PRIMARY KEY, label text);
INSERT INTO statuses VALUES ('a', 'A'), ('b', 'B');
