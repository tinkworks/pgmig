DELETE FROM public.tr WHERE (lang = 'de' AND term = 'no') OR (lang = 'fr' AND term = 'yes');
UPDATE public.tr SET t = 'non' WHERE lang = 'fr' AND term = 'no';
