#import <Foundation/Foundation.h>
#import <NaturalLanguage/NaturalLanguage.h>

// A missing OS asset is normal. Never request a download or retain user text.
double tree_ring_cosine(const char *a, const char *b) {
    @autoreleasepool {
        if (@available(macOS 11.0, *)) {
            @try {
                NLEmbedding *model = [NLEmbedding sentenceEmbeddingForLanguage:NLLanguageEnglish];
                NSUInteger count = model.dimension;
                if (count > 0 && count <= 2048) {
                    float x[2048], y[2048];
                    if (![model getVector:x forString:[NSString stringWithUTF8String:a]] ||
                        ![model getVector:y forString:[NSString stringWithUTF8String:b]]) return NAN;
                    double dot = 0, xx = 0, yy = 0;
                    for (NSUInteger i = 0; i < count; ++i) {
                        dot += x[i] * y[i];
                        xx += x[i] * x[i];
                        yy += y[i] * y[i];
                    }
                    return dot / sqrt(xx * yy);
                }
            } @catch (NSException *exception) {
                return NAN;
            }
        }
        return NAN;
    }
}
