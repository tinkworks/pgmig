-- renames a value: rows holding 'ok' will hold 'so so'
ALTER TYPE public.mood RENAME VALUE 'ok' TO 'so so';
UPDATE public.moods SET label = 'So so' WHERE m = 'so so';
