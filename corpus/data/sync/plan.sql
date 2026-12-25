DELETE FROM public.countries WHERE code = 'YU';
UPDATE public.countries SET name = 'Germany' WHERE code = 'DE';
INSERT INTO public.countries (code, name, population) VALUES
    ('FR', 'France', '68'),
    ('IT', 'Italy', NULL);
