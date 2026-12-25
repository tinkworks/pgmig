DELETE FROM public.roles WHERE code = 'guest';
UPDATE public.roles SET name = 'Administrator' WHERE code = 'admin';
INSERT INTO public.roles (code, name) VALUES
    ('user', 'User');
