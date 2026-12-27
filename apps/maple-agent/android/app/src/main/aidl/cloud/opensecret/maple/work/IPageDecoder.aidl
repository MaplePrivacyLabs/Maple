package cloud.opensecret.maple.work;

import android.os.ParcelFileDescriptor;
import android.os.SharedMemory;

// One read-only input and a fixed-size pixel buffer. No path or URL.
interface IPageDecoder {
    int[] decode(in ParcelFileDescriptor input, boolean pdf, int page, in SharedMemory pixels,
                 boolean scan, out String[] text);
}
