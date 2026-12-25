DELETE FROM public.plans WHERE code = 'c';
UPDATE public.plans SET label = 'Old' WHERE code = 'a';
INSERT INTO public.plans (code, label) VALUES
    ('d', 'Basic');
