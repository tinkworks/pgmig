ALTER TYPE public.mood ADD VALUE 'great' AFTER 'ok';
-- New enum values cannot be used in the transaction that adds them.
-- pgmig:commit
INSERT INTO public.moods (m, label) VALUES
    ('great', 'Great');
