package cloud.opensecret.maple.work;

import android.os.SharedMemory;
import android.os.Bundle;

// Only pixels from one rendered page. No PDF, path, prompt or credentials.
interface ITextReader {
    Bundle recognize(in SharedMemory pixels, int width, int height);
}
