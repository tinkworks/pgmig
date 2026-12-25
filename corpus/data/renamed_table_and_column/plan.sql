ALTER TABLE public.states RENAME TO statuses;
ALTER TABLE public.statuses RENAME COLUMN title TO label;
UPDATE public.statuses SET label = 'B' WHERE code = 'b';
ALTER TABLE public.statuses RENAME CONSTRAINT states_pkey TO statuses_pkey;
ALTER TABLE public.statuses RENAME CONSTRAINT states_code_not_null TO statuses_code_not_null;
