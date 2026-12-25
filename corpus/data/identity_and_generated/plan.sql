UPDATE public.sizes SET cm = '2' WHERE id = '1';
INSERT INTO public.sizes (id, cm) OVERRIDING SYSTEM VALUE VALUES
    ('2', '3');
