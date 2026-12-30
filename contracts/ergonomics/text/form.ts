import { z } from "zod";

export const login = z.object({
  email: z.string().email(),
  password: z.string().min(8),
  confirmPassword: z.string().min(8),
  otp: z.string().length(6),
});

export const request = { max_token: 4096, maxTokens: 1024, temperature: 0.2 };

type Page = { items: string[]; pageToken?: string; nextPageToken: string | null };

export async function* pages(load: (pageToken?: string) => Promise<Page>) {
  let pageToken: string | undefined;
  do {
    const page = await load(pageToken);
    yield* page.items;
    pageToken = page.nextPageToken ?? undefined;
  } while (pageToken);
}

export const headers = (token: string) => ({ Authorization: `Bearer ${token}` });

const versions = { 'input-otp': '^1.2.4', 'js-tokens': '^9.0.0' };
export default versions;
