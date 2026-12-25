INSERT INTO public.regions (code) VALUES
    ('new');
DELETE FROM public.cities WHERE id = '2';
UPDATE public.cities SET region = 'new' WHERE id = '1';
INSERT INTO public.cities (id, region) VALUES
    ('4', 'new');
DELETE FROM public.regions WHERE code IN ('gone', 'old');
