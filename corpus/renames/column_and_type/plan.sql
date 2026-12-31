ALTER TABLE public.players RENAME COLUMN score TO points;
ALTER TABLE public.players ALTER COLUMN points TYPE bigint;
ALTER TABLE public.players RENAME CONSTRAINT players_score_not_null TO players_points_not_null;
