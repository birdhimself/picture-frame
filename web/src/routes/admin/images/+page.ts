import { loadImages } from '#lib/images.js';
import { loadLibrary } from '#lib/library.js';
import { loadConfig } from '#lib/config.js';
import type { ConfigDto } from '#lib/api/types.gen.js';
import type { PageLoad } from './$types';

function errorMessage(result: PromiseSettledResult<unknown>): string | undefined {
	if (result.status !== 'rejected') return undefined;
	if (result.reason instanceof Error) return result.reason.message;
	return 'unknown';
}

function albumUrl(config: ConfigDto | null, backend: string | undefined): string | null {
	if (backend === 'immich') return config?.library.immich.share_url ?? null;
	if (backend === 'icloud') return config?.library.icloud.share_url ?? null;
	return null;
}

export const load: PageLoad = async ({ fetch }) => {
	const [imagesResult, libraryResult] = await Promise.allSettled([
		loadImages(fetch),
		loadLibrary(fetch)
	]);
	const images = imagesResult.status === 'fulfilled' ? imagesResult.value : null;
	// On library load failure, return null so the UI surfaces the error and
	// disables upload/delete instead of guessing a default backend.
	const library = libraryResult.status === 'fulfilled' ? libraryResult.value : null;
	const config = library ? await loadConfig(fetch) : null;
	return {
		images,
		imagesError: errorMessage(imagesResult),
		library,
		libraryError: errorMessage(libraryResult),
		shareUrl: albumUrl(config, library?.backend),
		shuffleOn: config?.slideshow.randomize ?? false
	};
};
